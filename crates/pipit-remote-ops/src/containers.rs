use std::collections::{BTreeMap, VecDeque};
use std::time::{Duration, Instant};

use serde_json::Value;
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

use crate::{OpsError, RemoteOps};

const INVENTORY_TIMEOUT: Duration = Duration::from_secs(15);
const STATS_TIMEOUT: Duration = Duration::from_secs(6);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Engine {
    Docker,
    Podman,
}

impl Engine {
    pub const fn command(self) -> &'static str {
        match self {
            Self::Docker => "docker",
            Self::Podman => "podman",
        }
    }
}

#[derive(Clone, Debug)]
pub enum Availability {
    Ready(Engine, String),
    Missing,
    PermissionDenied,
    Unavailable,
}

#[derive(Clone, Debug, Default)]
pub struct Resources {
    pub cpu: String,
    pub memory: String,
}

#[derive(Clone, Debug)]
pub struct Container {
    pub id: String,
    pub name: String,
    pub image: String,
    pub state: String,
    pub project: Option<String>,
    pub service: Option<String>,
    pub resources: Option<Resources>,
}

#[derive(Clone, Debug, Default)]
pub struct Inventory {
    pub containers: Vec<Container>,
    pub images: Vec<String>,
    pub volumes: Vec<String>,
}

impl Inventory {
    pub fn has_running_containers(&self) -> bool {
        self.containers.iter().any(|container| {
            let state = container.state.trim().to_ascii_lowercase();
            state == "running" || state == "up" || state.starts_with("up ")
        })
    }

    pub fn apply_stats(&mut self, stats: &BTreeMap<String, Resources>) {
        for container in &mut self.containers {
            let resource = stats
                .get(&container.id)
                .or_else(|| container.id.get(..12).and_then(|short| stats.get(short)))
                .or_else(|| stats.get(&container.name));
            if let Some(resource) = resource {
                container.resources = Some(resource.clone());
            }
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct ContainerDetails {
    pub image: String,
    pub status: String,
    pub command: String,
    pub restart_policy: String,
    pub ports: Vec<ContainerPort>,
    pub networks: Vec<String>,
    pub environment: Vec<String>,
    pub mounts: Vec<ContainerMount>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ContainerPort {
    pub container: String,
    /// None means exposed in the container but not published on the host.
    pub host: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ContainerMount {
    pub source: String,
    pub destination: String,
    pub kind: String,
    pub read_only: Option<bool>,
}

impl std::fmt::Display for ContainerMount {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let access = match self.read_only {
            Some(true) => "ro",
            Some(false) => "rw",
            None => "unknown",
        };
        write!(f, "{} → {} [{access}]", self.source, self.destination)
    }
}

#[derive(Clone, Copy, Debug)]
pub enum ContainerAction {
    Start,
    Stop,
    Restart,
    Remove,
    Prune,
    PruneBuildCache,
}

impl ContainerAction {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Start => "Start",
            Self::Stop => "Stop",
            Self::Restart => "Restart",
            Self::Remove => "Remove",
            Self::Prune => "Prune unused images",
            Self::PruneBuildCache => "Prune build cache",
        }
    }

    pub const fn label_zh(self) -> &'static str {
        match self {
            Self::Start => "启动",
            Self::Stop => "停止",
            Self::Restart => "重启",
            Self::Remove => "删除",
            Self::Prune => "清理未使用镜像",
            Self::PruneBuildCache => "清理构建缓存",
        }
    }
}

impl RemoteOps {
    pub async fn detect_engine(&self, stop: &CancellationToken) -> Result<Availability, OpsError> {
        let mut unavailable = false;
        let mut denied = false;
        for engine in [Engine::Docker, Engine::Podman] {
            let binary = engine.command();
            let version = match engine {
                Engine::Docker => "version --format '{{.Server.Version}}'",
                Engine::Podman => "info --format '{{.Version.Version}}'",
            };
            let probe = self
                .capture(
                    &format!("command -v {binary} >/dev/null 2>&1 || exit 127; {binary} {version}"),
                    stop,
                )
                .await?;
            if probe.code == Some(0) && !probe.output.trim().is_empty() {
                return Ok(Availability::Ready(
                    engine,
                    probe.output.trim().chars().take(96).collect(),
                ));
            }
            match probe.error() {
                OpsError::Unsupported => {}
                OpsError::Permission => denied = true,
                _ => unavailable = true,
            }
        }
        Ok(if denied {
            Availability::PermissionDenied
        } else if unavailable {
            Availability::Unavailable
        } else {
            Availability::Missing
        })
    }

    pub async fn inventory(
        &self,
        engine: Engine,
        stop: &CancellationToken,
    ) -> Result<Inventory, OpsError> {
        let mut inventory = self.inventory_core(engine, stop).await?;
        if inventory.has_running_containers() && !stop.is_cancelled() {
            if let Ok(stats) = self.container_stats(engine, stop).await {
                inventory.apply_stats(&stats);
            }
        }
        Ok(inventory)
    }

    pub async fn inventory_core(
        &self,
        engine: Engine,
        stop: &CancellationToken,
    ) -> Result<Inventory, OpsError> {
        let prefix = engine.command();
        let nonce = uuid::Uuid::new_v4().simple().to_string();
        let containers_marker = format!("--PIPIT-CONTAINERS-{nonce}--");
        let images_marker = format!("--PIPIT-IMAGES-{nonce}--");
        let volumes_marker = format!("--PIPIT-VOLUMES-{nonce}--");
        let command = format!(
            "printf '\\n{containers_marker}\\n'; {prefix} ps -a --no-trunc --format '{{{{json .}}}}' || exit 1; \
             printf '\\n{images_marker}\\n'; {prefix} images --format '{{{{json .}}}}' 2>/dev/null; \
             printf '\\n{volumes_marker}\\n'; {prefix} volume ls --format '{{{{json .}}}}' 2>/dev/null; exit 0"
        );
        let output = self
            .capture_with_timeout(&command, INVENTORY_TIMEOUT, stop)
            .await?
            .checked()?;
        parse_core_inventory(&output, &containers_marker, &images_marker, &volumes_marker)
    }

    pub async fn container_stats(
        &self,
        engine: Engine,
        stop: &CancellationToken,
    ) -> Result<BTreeMap<String, Resources>, OpsError> {
        let prefix = engine.command();
        let command = format!(
            "if command -v timeout >/dev/null 2>&1; then \
             timeout 5 {prefix} stats --no-stream --no-trunc --format '{{{{json .}}}}' 2>/dev/null; \
             else {prefix} stats --no-stream --no-trunc --format '{{{{json .}}}}' 2>/dev/null; fi"
        );
        let capture = self
            .capture_with_timeout(&command, STATS_TIMEOUT, stop)
            .await?;
        if capture.code != Some(0) {
            return Ok(BTreeMap::new());
        }
        Ok(parse_stats(&capture.output))
    }

    pub async fn inspect_container(
        &self,
        engine: Engine,
        id: &str,
        stop: &CancellationToken,
    ) -> Result<ContainerDetails, OpsError> {
        let id = container_id(id)?;
        let capture = self
            .capture(
                &format!("{} inspect --type container {id}", engine.command()),
                stop,
            )
            .await?;
        parse_container_details(&capture.checked()?)
    }

    pub async fn container_action(
        &self,
        engine: Engine,
        id: Option<&str>,
        action: ContainerAction,
        stop: &CancellationToken,
    ) -> Result<(), OpsError> {
        let prefix = engine.command();
        let command = match action {
            ContainerAction::Prune => format!("{prefix} image prune --force"),
            ContainerAction::PruneBuildCache if engine == Engine::Docker => {
                "docker builder prune --force".to_owned()
            }
            ContainerAction::PruneBuildCache => return Err(OpsError::Unsupported),
            action => {
                let id = container_id(id.ok_or(OpsError::Invalid)?)?;
                let subcommand = match action {
                    ContainerAction::Start => "start",
                    ContainerAction::Stop => "stop",
                    ContainerAction::Restart => "restart",
                    ContainerAction::Remove => "rm",
                    ContainerAction::Prune | ContainerAction::PruneBuildCache => unreachable!(),
                };
                format!("{prefix} {subcommand} {id}")
            }
        };
        self.capture(&command, stop).await?.checked()?;
        Ok(())
    }

    pub fn container_shell(engine: Engine, id: &str) -> Result<String, OpsError> {
        Ok(format!(
            "{} exec -it {} sh -c 'if command -v bash >/dev/null 2>&1; then exec bash; else exec sh; fi'",
            engine.command(),
            container_id(id)?
        ))
    }

    pub async fn stream_container_logs(
        &self,
        engine: Engine,
        id: &str,
        lines: usize,
        follow: bool,
        stop: &CancellationToken,
        tx: watch::Sender<String>,
    ) -> Result<(), OpsError> {
        let id = container_id(id)?;
        let lines = lines.clamp(1, 2000);
        let follow_flag = if follow { "--follow" } else { "" };
        let command = format!(
            "{} logs --tail {lines} {follow_flag} {id}",
            engine.command()
        );
        let mut logs = Logs::new(lines);
        let mut sent = None;
        let result = self
            .exec(
                &command,
                if follow {
                    Duration::from_secs(3600)
                } else {
                    Duration::from_secs(12)
                },
                stop,
                |bytes, _is_stderr| {
                    logs.push(bytes);
                    if sent.is_none_or(|at: Instant| at.elapsed() >= Duration::from_millis(60)) {
                        let _ = tx.send(logs.text());
                        sent = Some(Instant::now());
                    }
                    Ok(())
                },
            )
            .await;
        let text = logs.text();
        let _ = tx.send(text.clone());
        match result {
            Ok(Some(0)) | Err(OpsError::Cancelled) => Ok(()),
            Ok(code) => Err(crate::Capture {
                code,
                output: text,
                stderr: String::new(),
            }
            .error()),
            Err(error) => Err(error),
        }
    }
}

fn container_id(value: &str) -> Result<&str, OpsError> {
    if (12..=64).contains(&value.len()) && value.bytes().all(|c| c.is_ascii_hexdigit()) {
        Ok(value)
    } else {
        Err(OpsError::Invalid)
    }
}

fn parse_container_details(output: &str) -> Result<ContainerDetails, OpsError> {
    let value: Value = serde_json::from_str(output).map_err(|_| OpsError::Invalid)?;
    let details = value
        .as_array()
        .and_then(|items| items.first())
        .unwrap_or(&value);
    if !details.is_object() {
        return Err(OpsError::Invalid);
    }
    let config = &details["Config"];
    let configured = &details["HostConfig"]["PortBindings"];
    let published = &details["NetworkSettings"]["Ports"];
    let mut ports = BTreeMap::new();
    for source in [&config["ExposedPorts"], configured, published] {
        if let Some(source) = source.as_object() {
            for port in source.keys() {
                // Stopped containers can have null runtime bindings; keep their configured mapping.
                let bindings = published[port]
                    .as_array()
                    .filter(|items| !items.is_empty())
                    .or_else(|| configured[port].as_array());
                let hosts: Vec<_> = bindings
                    .into_iter()
                    .flatten()
                    .filter_map(|binding| {
                        let host_port = field(binding, &["HostPort"]);
                        if host_port.is_empty() {
                            return None;
                        }
                        let host_ip = field(binding, &["HostIp", "HostIP"]);
                        let host_ip = if host_ip.is_empty() {
                            "0.0.0.0"
                        } else {
                            &host_ip
                        };
                        Some(if host_ip.contains(':') {
                            format!("[{host_ip}]:{host_port}")
                        } else {
                            format!("{host_ip}:{host_port}")
                        })
                    })
                    .collect();
                ports.insert(port.clone(), hosts);
            }
        }
    }
    let ports = ports
        .into_iter()
        .flat_map(|(container, hosts)| {
            if hosts.is_empty() {
                vec![ContainerPort {
                    container,
                    host: None,
                }]
            } else {
                hosts
                    .into_iter()
                    .map(|host| ContainerPort {
                        container: container.clone(),
                        host: Some(host),
                    })
                    .collect()
            }
        })
        .collect();
    let mounts = details["Mounts"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|mount| {
            let kind = field(mount, &["Type"]);
            let source = mount["Source"]
                .as_str()
                .filter(|text| !text.is_empty())
                .or_else(|| mount["Name"].as_str())
                .unwrap_or(&kind)
                .to_owned();
            let read_only = mount["RW"].as_bool().map(|rw| !rw).or_else(|| {
                mount["Mode"].as_str().and_then(|mode| {
                    mode.split(',').find_map(|flag| match flag {
                        "ro" => Some(true),
                        "rw" => Some(false),
                        _ => None,
                    })
                })
            });
            ContainerMount {
                source,
                destination: field(mount, &["Destination"]),
                kind,
                read_only,
            }
        })
        .collect();
    let networks = details["NetworkSettings"]["Networks"]
        .as_object()
        .into_iter()
        .flatten()
        .map(|(name, network)| {
            let addresses: Vec<_> = ["IPAddress", "GlobalIPv6Address"]
                .into_iter()
                .filter_map(|key| network[key].as_str().filter(|text| !text.is_empty()))
                .collect();
            if addresses.is_empty() {
                name.clone()
            } else {
                format!("{name} · {}", addresses.join(" · "))
            }
        })
        .collect();
    let mut command = field(details, &["Path"]);
    if let Some(args) = details["Args"].as_array() {
        for arg in args.iter().filter_map(Value::as_str) {
            if !command.is_empty() {
                command.push(' ');
            }
            command.push_str(arg);
        }
    }
    if command.is_empty() {
        command = config["Cmd"]
            .as_array()
            .map(|args| {
                args.iter()
                    .filter_map(Value::as_str)
                    .collect::<Vec<_>>()
                    .join(" ")
            })
            .unwrap_or_else(|| field(config, &["Cmd"]));
    }
    Ok(ContainerDetails {
        image: field(config, &["Image"]),
        status: field(&details["State"], &["Status"]),
        command,
        restart_policy: field(&details["HostConfig"]["RestartPolicy"], &["Name"]),
        ports,
        networks,
        environment: config["Env"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect(),
        mounts,
    })
}

fn field(value: &Value, keys: &[&str]) -> String {
    keys.iter()
        .find_map(|key| match &value[*key] {
            Value::String(text) => Some(text.clone()),
            Value::Array(items) => Some(
                items
                    .iter()
                    .filter_map(Value::as_str)
                    .collect::<Vec<_>>()
                    .join(", "),
            ),
            Value::Number(number) => Some(number.to_string()),
            _ => None,
        })
        .unwrap_or_default()
}

fn entries(text: &str) -> Result<Vec<Value>, OpsError> {
    let text = text.trim();
    if text.starts_with('[') {
        return serde_json::from_str(text).map_err(|_| OpsError::Invalid);
    }
    text.lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| serde_json::from_str(line).map_err(|_| OpsError::Invalid))
        .collect()
}

fn label(entry: &Value, key: &str) -> Option<String> {
    let labels = &entry["Labels"];
    labels
        .get(key)
        .and_then(Value::as_str)
        .or_else(|| {
            labels
                .as_str()?
                .split(',')
                .filter_map(|label| label.split_once('='))
                .find_map(|(name, value)| (name.trim() == key).then_some(value))
        })
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
}

fn parse_stats(stats: &str) -> BTreeMap<String, Resources> {
    entries(stats)
        .unwrap_or_default()
        .iter()
        .map(|entry| {
            (
                field(entry, &["ID", "Id", "Container", "Name"]),
                Resources {
                    cpu: field(entry, &["CPUPerc", "CPU", "CPUPercent"]),
                    memory: field(entry, &["MemUsage", "MemUsageBytes", "Memory"]),
                },
            )
        })
        .collect()
}

fn parse_core_inventory(
    output: &str,
    containers_marker: &str,
    images_marker: &str,
    volumes_marker: &str,
) -> Result<Inventory, OpsError> {
    let normalized = output.replace("\r\n", "\n");
    let (_, after_start) = normalized
        .split_once(&format!("{containers_marker}\n"))
        .ok_or(OpsError::Invalid)?;
    let (containers, rest) = after_start
        .split_once(&format!("\n{images_marker}\n"))
        .ok_or(OpsError::Invalid)?;
    let (images, volumes) = rest
        .split_once(&format!("\n{volumes_marker}\n"))
        .ok_or(OpsError::Invalid)?;
    let mut containers: Vec<_> = entries(containers)?
        .iter()
        .filter_map(|entry| {
            let id = field(entry, &["ID", "Id"]);
            container_id(&id).ok()?;
            let name = field(entry, &["Names", "Name"]);
            Some(Container {
                id,
                name,
                image: field(entry, &["Image", "ImageName"]),
                state: field(entry, &["State", "Status"]),
                project: label(entry, "com.docker.compose.project")
                    .or_else(|| label(entry, "io.podman.compose.project")),
                service: label(entry, "com.docker.compose.service"),
                resources: None,
            })
        })
        .collect();
    fn group_rank(project: Option<&str>) -> (u8, &str) {
        match project {
            Some("root") => (0, "root"),
            Some(name) => (1, name),
            None => (2, ""),
        }
    }
    containers.sort_by(|a, b| {
        (group_rank(a.project.as_deref()), &a.service, &a.name).cmp(&(
            group_rank(b.project.as_deref()),
            &b.service,
            &b.name,
        ))
    });
    let images = entries(images)
        .unwrap_or_default()
        .iter()
        .map(|entry| {
            let name = field(entry, &["Repository", "Names", "Name"]);
            let tag = field(entry, &["Tag"]);
            let size = field(entry, &["Size", "VirtualSize"]);
            if tag.is_empty() {
                format!("{name} · {size}")
            } else {
                format!("{name}:{tag} · {size}")
            }
        })
        .collect();
    let volumes = entries(volumes)
        .unwrap_or_default()
        .iter()
        .map(|entry| {
            format!(
                "{} · {}",
                field(entry, &["Name"]),
                field(entry, &["Driver"])
            )
        })
        .collect();
    Ok(Inventory {
        containers,
        images,
        volumes,
    })
}

pub struct Logs {
    lines: VecDeque<Vec<u8>>,
    partial: Vec<u8>,
    limit: usize,
    bytes: usize,
}

impl Logs {
    fn new(limit: usize) -> Self {
        Self {
            lines: VecDeque::new(),
            partial: Vec::new(),
            limit,
            bytes: 0,
        }
    }

    fn push(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            if byte == b'\n' {
                self.bytes += self.partial.len();
                self.lines.push_back(std::mem::take(&mut self.partial));
                while self.lines.len() > self.limit || self.bytes > 512 * 1024 {
                    self.bytes -= self.lines.pop_front().map_or(0, |line| line.len());
                }
            } else if self.partial.len() < 4096 {
                self.partial.push(byte);
            }
        }
    }

    fn text(&self) -> String {
        let mut output = String::with_capacity(self.bytes + self.lines.len() + self.partial.len());
        for line in &self.lines {
            output.push_str(String::from_utf8_lossy(line).trim_end_matches('\r'));
            output.push('\n');
        }
        output.push_str(&String::from_utf8_lossy(&self.partial));
        output
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inspect_includes_multiple_bindings_exposed_ports_mount_access_and_networks() {
        let details = parse_container_details(&serde_json::json!([{
            "Config": {"Image": "nginx:alpine", "Env": ["TOKEN=secret"], "ExposedPorts": {"80/tcp": {}, "443/tcp": {}}},
            "Path": "/entrypoint.sh", "Args": ["nginx", "-g", "daemon off;"],
            "State": {"Status": "running"},
            "HostConfig": {"RestartPolicy": {"Name": "unless-stopped"}, "PortBindings": {"80/tcp": [{"HostIp": "127.0.0.1", "HostPort": "9999"}]}},
            "NetworkSettings": {
                "Ports": {"80/tcp": [{"HostIp": "0.0.0.0", "HostPort": "8080"}, {"HostIp": "::", "HostPort": "8080"}], "443/tcp": null},
                "Networks": {"frontend": {"IPAddress": "172.20.0.4", "GlobalIPv6Address": "fd00::4"}}
            },
            "Mounts": [
                {"Type": "bind", "Source": "/srv/config", "Destination": "/etc/nginx", "RW": false},
                {"Type": "volume", "Name": "cache", "Source": "", "Destination": "/var/cache", "RW": true}
            ]
        }]).to_string()).unwrap();
        assert_eq!(details.image, "nginx:alpine");
        assert_eq!(details.status, "running");
        assert_eq!(details.command, "/entrypoint.sh nginx -g daemon off;");
        assert_eq!(details.restart_policy, "unless-stopped");
        assert_eq!(
            details.ports,
            vec![
                ContainerPort {
                    container: "443/tcp".into(),
                    host: None
                },
                ContainerPort {
                    container: "80/tcp".into(),
                    host: Some("0.0.0.0:8080".into())
                },
                ContainerPort {
                    container: "80/tcp".into(),
                    host: Some("[::]:8080".into())
                },
            ]
        );
        assert_eq!(details.mounts[0].read_only, Some(true));
        assert_eq!(details.mounts[1].source, "cache");
        assert_eq!(details.mounts[1].read_only, Some(false));
        assert_eq!(details.networks, ["frontend · 172.20.0.4 · fd00::4"]);
        assert_eq!(details.environment, ["TOKEN=secret"]);
    }

    #[test]
    fn stopped_inspect_keeps_configured_ports_and_does_not_invent_mount_permissions() {
        let details = parse_container_details(
            r#"[{
            "Config":{"Cmd":["redis-server","--port","6379"]},
            "State":{"Status":"exited"},
            "HostConfig":{"PortBindings":{"6379/tcp":[{"HostIp":"","HostPort":"16379"}]}},
            "NetworkSettings":{"Ports":null},
            "Mounts":[
                {"Type":"bind","Source":"/data","Destination":"/data","Mode":"ro,rbind"},
                {"Type":"tmpfs","Destination":"/run"}
            ]
        }]"#,
        )
        .unwrap();
        assert_eq!(details.ports[0].host.as_deref(), Some("0.0.0.0:16379"));
        assert_eq!(details.status, "exited");
        assert_eq!(details.command, "redis-server --port 6379");
        assert_eq!(details.mounts[0].read_only, Some(true));
        assert_eq!(details.mounts[1].read_only, None);
        assert_eq!(details.mounts[1].source, "tmpfs");
        assert!(details.networks.is_empty());
        assert!(parse_container_details("[]").is_err());
        assert!(parse_container_details("null").is_err());
    }

    #[test]
    fn inventory_groups_compose_json_and_matches_usage() {
        let core_output = "banner noise\n--PIPIT-CONTAINERS--\n{\"ID\":\"ab12345678901234\",\"Names\":\"web\",\"Image\":\"test\",\"State\":\"running\",\"Labels\":\"com.docker.compose.project=fixture,com.docker.compose.service=web\"}\n--PIPIT-IMAGES--\n{\"Repository\":\"fixture\",\"Tag\":\"latest\",\"Size\":\"40 MB\"}\n--PIPIT-VOLUMES--\n{\"Name\":\"fixture-state\",\"Driver\":\"local\"}";
        let stats_output =
            r#"{"ID":"ab12345678901234","CPUPerc":"2%","MemUsage":"24 MiB / 1 GiB"}"#;
        let mut inventory = parse_core_inventory(
            core_output,
            "--PIPIT-CONTAINERS--",
            "--PIPIT-IMAGES--",
            "--PIPIT-VOLUMES--",
        )
        .unwrap();
        assert!(inventory.has_running_containers());
        inventory.apply_stats(&parse_stats(stats_output));
        let app = &inventory.containers[0];
        assert_eq!(app.project.as_deref(), Some("fixture"));
        assert_eq!(app.service.as_deref(), Some("web"));
        assert_eq!(app.resources.as_ref().unwrap().cpu, "2%");
        assert_eq!(inventory.volumes, ["fixture-state · local"]);
        assert!(RemoteOps::container_shell(Engine::Docker, "invalid id").is_err());
    }

    #[test]
    fn inventory_prioritizes_root_compose_over_other_projects_and_standalone() {
        let core_output = "\n--PIPIT-CONTAINERS--\n\
{\"ID\":\"aa12345678901234\",\"Names\":\"solo\",\"Image\":\"alpine\",\"State\":\"running\",\"Labels\":\"\"}\n\
{\"ID\":\"bb12345678901234\",\"Names\":\"app\",\"Image\":\"nginx\",\"State\":\"running\",\"Labels\":\"com.docker.compose.project=alpha,com.docker.compose.service=web\"}\n\
{\"ID\":\"cc12345678901234\",\"Names\":\"root-db\",\"Image\":\"postgres\",\"State\":\"running\",\"Labels\":\"com.docker.compose.project=root,com.docker.compose.service=db\"}\n\
--PIPIT-IMAGES--\n\n--PIPIT-VOLUMES--\n";
        let inventory = parse_core_inventory(
            core_output,
            "--PIPIT-CONTAINERS--",
            "--PIPIT-IMAGES--",
            "--PIPIT-VOLUMES--",
        )
        .unwrap();
        let names: Vec<_> = inventory
            .containers
            .iter()
            .map(|c| c.name.as_str())
            .collect();
        assert_eq!(names, ["root-db", "app", "solo"]);
    }

    #[test]
    fn streamed_log_tail_is_utf8_safe_and_bounded() {
        let mut buffer = Logs::new(2);
        let fixture = "one\nsecond\n中文";
        for byte in fixture.bytes() {
            buffer.push(&[byte]);
        }
        buffer.push(b"\nlast\n");
        assert_eq!(buffer.text(), "中文\nlast\n");
    }
}
