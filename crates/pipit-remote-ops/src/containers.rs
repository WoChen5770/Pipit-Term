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
    pub environment: Vec<String>,
    pub mounts: Vec<String>,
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
        let value: Value =
            serde_json::from_str(&capture.checked()?).map_err(|_| OpsError::Invalid)?;
        let details = value
            .as_array()
            .and_then(|items| items.first())
            .ok_or(OpsError::Invalid)?;
        let environment = details["Config"]["Env"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect();
        let mounts = details["Mounts"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|mount| {
                format!(
                    "{} → {} [{}]",
                    field(mount, &["Source", "Name"]),
                    field(mount, &["Destination"]),
                    if mount["RW"] == true { "rw" } else { "ro" }
                )
            })
            .collect();
        Ok(ContainerDetails {
            environment,
            mounts,
        })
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
