use tokio_util::sync::CancellationToken;

use crate::{OpsError, RemoteOps};

const PROCESSES: &str = "LC_ALL=C ps -ww -eo pid=,ppid=,user=,pcpu=,pmem=,rss=,etime=,comm=,args=";
const FALLBACK_PS: &str = "LC_ALL=C ps -o pid,ppid,user,comm,args";

#[derive(Clone, Debug)]
pub struct Process {
    pub pid: u32,
    pub ppid: u32,
    pub user: String,
    pub cpu: f32,
    pub memory: f32,
    pub rss_kib: u64,
    pub elapsed: String,
    pub name: String,
    pub command: String,
}

impl Process {
    pub fn critical(&self) -> bool {
        self.pid == 1
            || self.name.starts_with("sshd")
            || matches!(
                self.name.as_str(),
                "init" | "systemd" | "kthreadd" | "dockerd" | "containerd"
            )
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemoteUser {
    pub uid: u32,
    pub name: String,
}

impl RemoteUser {
    pub fn can_signal(&self, target_user: &str) -> bool {
        self.uid == 0
            || (!self.name.is_empty() && self.name == target_user)
            || target_user == self.uid.to_string()
    }

    pub fn can_signal_uid(&self, owner_uid: u32) -> bool {
        self.uid == 0 || self.uid == owner_uid
    }
}

#[derive(Clone, Debug)]
pub struct ProcessDetails {
    pub pid: u32,
    pub command: String,
    pub environment: Option<Vec<String>>,
    pub owner_uid: Option<u32>,
    start_ticks: u64,
}

#[derive(Clone, Copy, Debug)]
pub enum Signal {
    Terminate,
    Kill,
}

impl Signal {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Terminate => "SIGTERM",
            Self::Kill => "SIGKILL",
        }
    }

    const fn flag(self) -> &'static str {
        match self {
            Self::Terminate => "TERM",
            Self::Kill => "KILL",
        }
    }
}

#[derive(Clone, Debug)]
pub struct ListeningPort {
    pub protocol: String,
    pub address: String,
    pub port: u16,
    pub process: Option<String>,
    pub pid: Option<u32>,
}

impl RemoteOps {
    pub async fn current_user(&self, stop: &CancellationToken) -> Result<RemoteUser, OpsError> {
        let output = self
            .capture("LC_ALL=C id -u; LC_ALL=C id -un", stop)
            .await?
            .checked()?;
        let mut lines = output.lines().map(str::trim).filter(|l| !l.is_empty());
        let uid = lines
            .next()
            .and_then(|s| s.parse::<u32>().ok())
            .ok_or(OpsError::Invalid)?;
        let name = lines.next().unwrap_or_default().to_owned();
        Ok(RemoteUser { uid, name })
    }

    pub async fn processes(&self, stop: &CancellationToken) -> Result<Vec<Process>, OpsError> {
        let result = self.capture(PROCESSES, stop).await?;
        if result.code == Some(0) {
            Ok(result
                .output
                .lines()
                .filter_map(|line| parse_process(line, true))
                .collect())
        } else {
            Ok(self
                .capture(FALLBACK_PS, stop)
                .await?
                .checked()?
                .lines()
                .filter_map(|line| parse_process(line, false))
                .collect())
        }
    }

    pub async fn process_details(
        &self,
        pid: u32,
        stop: &CancellationToken,
    ) -> Result<ProcessDetails, OpsError> {
        if pid == 0 {
            return Err(OpsError::Invalid);
        }
        let nonce = uuid::Uuid::new_v4().simple().to_string();
        let args_marker = format!("\n--PIPIT-ARGS-{nonce}--\n");
        let env_marker = format!("\n--PIPIT-ENV-{nonce}--\n");
        let uid_marker = format!("\n--PIPIT-UID-{nonce}--\n");
        let stat_marker = format!("\n--PIPIT-STAT-{nonce}--\n");
        let no_access = format!("PIPIT_NO_ACCESS_{nonce}");
        let command = format!(
            "p=/proc/{pid}; cat \"$p/stat\" || exit $?; printf '\\n--PIPIT-ARGS-{nonce}--\\n'; \
             head -c 65536 \"$p/cmdline\" || exit $?; printf '\\n--PIPIT-ENV-{nonce}--\\n'; \
             if [ -r \"$p/environ\" ]; then head -c 131072 \"$p/environ\" 2>/dev/null || printf '{no_access}'; \
             else printf '{no_access}'; fi; printf '\\n--PIPIT-UID-{nonce}--\\n'; \
             awk '/^Uid:/{{print $2; exit}}' \"$p/status\" 2>/dev/null || true; \
             printf '\\n--PIPIT-STAT-{nonce}--\\n'; cat \"$p/stat\""
        );
        let output = self.capture(&command, stop).await?.checked()?;
        let (stat, rest) = output.split_once(&args_marker).ok_or(OpsError::Invalid)?;
        let (arguments, rest) = rest.split_once(&env_marker).ok_or(OpsError::Invalid)?;
        let (environment, rest) = rest.split_once(&uid_marker).ok_or(OpsError::Invalid)?;
        let (uid_text, final_stat) = rest.rsplit_once(&stat_marker).ok_or(OpsError::Invalid)?;
        let owner_uid = uid_text.trim().parse::<u32>().ok();
        let start_ticks = start_time(stat).ok_or(OpsError::Invalid)?;
        if start_time(final_stat) != Some(start_ticks) {
            return Err(OpsError::StaleProcess);
        }
        let environment = (environment != no_access).then(|| {
            environment
                .split_terminator('\0')
                .map(str::to_owned)
                .collect()
        });
        Ok(ProcessDetails {
            pid,
            command: arguments
                .split_terminator('\0')
                .collect::<Vec<_>>()
                .join(" "),
            environment,
            owner_uid,
            start_ticks,
        })
    }

    pub async fn signal(
        &self,
        process: &ProcessDetails,
        signal: Signal,
        stop: &CancellationToken,
    ) -> Result<(), OpsError> {
        let pid = process.pid;
        if pid == 0 {
            return Err(OpsError::Invalid);
        }
        let identity = process.start_ticks;
        let signal = signal.flag();
        let action = format!(
            "set -f; raw=$(cat /proc/{pid}/stat 2>/dev/null) || exit 3; set -- ${{raw##*) }}; \
             [ \"${{20}}\" = '{identity}' ] || exit 3; kill -s {signal} {pid}"
        );
        let result = self.capture(&action, stop).await?;
        if result.code == Some(3) {
            return Err(OpsError::StaleProcess);
        }
        result.checked()?;
        Ok(())
    }

    pub async fn listening_ports(
        &self,
        stop: &CancellationToken,
    ) -> Result<Vec<ListeningPort>, OpsError> {
        let output = self.capture("LC_ALL=C ss -H -tulnp", stop).await?;
        if output.code == Some(0) {
            Ok(output.output.lines().filter_map(parse_ss).collect())
        } else {
            Ok(self
                .capture("LC_ALL=C netstat -tulnp", stop)
                .await?
                .checked()?
                .lines()
                .filter_map(parse_netstat)
                .collect())
        }
    }
}

fn start_time(stat: &str) -> Option<u64> {
    stat.rsplit_once(") ")?
        .1
        .split_whitespace()
        .nth(19)?
        .parse()
        .ok()
}

fn field<'a>(rest: &mut &'a str) -> Option<&'a str> {
    let line = rest.trim_start();
    if line.is_empty() {
        return None;
    }
    let boundary = line.find(char::is_whitespace).unwrap_or(line.len());
    *rest = &line[boundary..];
    Some(&line[..boundary])
}

fn number(text: Option<&str>) -> f32 {
    text.and_then(|text| text.parse::<f32>().ok())
        .filter(|value| value.is_finite() && *value >= 0.)
        .unwrap_or_default()
}

fn parse_process(mut line: &str, full: bool) -> Option<Process> {
    let pid = field(&mut line)?.parse().ok()?;
    let ppid = field(&mut line)?.parse().ok()?;
    let user = field(&mut line)?.to_owned();
    let (cpu, memory, rss_kib, elapsed) = if full {
        let cpu = number(field(&mut line));
        let memory = number(field(&mut line));
        let rss = field(&mut line)?.parse().unwrap_or(0);
        let elapsed = field(&mut line)?.to_owned();
        (cpu, memory, rss, elapsed)
    } else {
        (0., 0., 0, String::new())
    };
    let name = field(&mut line)?.to_owned();
    Some(Process {
        pid,
        ppid,
        user,
        cpu,
        memory,
        rss_kib,
        elapsed,
        name,
        command: line.trim().to_owned(),
    })
}

fn endpoint(text: &str) -> Option<(String, u16)> {
    let (address, port) = text.rsplit_once(':')?;
    Some((
        address.trim_matches(['[', ']']).to_owned(),
        port.parse().ok()?,
    ))
}

fn parse_ss(mut line: &str) -> Option<ListeningPort> {
    let protocol = field(&mut line)?.to_owned();
    if !matches!(protocol.as_str(), "tcp" | "udp") {
        return None;
    }
    for _ in 0..3 {
        field(&mut line)?;
    }
    let (address, port) = endpoint(field(&mut line)?)?;
    let _ = field(&mut line);
    let process = line
        .split_once("((\"")
        .and_then(|(_, tail)| tail.split_once("\","))
        .map(|(name, _)| name.to_owned());
    let pid = line
        .split_once("pid=")
        .and_then(|(_, tail)| tail.split([',', ')']).next()?.parse().ok());
    Some(ListeningPort {
        protocol,
        address,
        port,
        process,
        pid,
    })
}

fn parse_netstat(line: &str) -> Option<ListeningPort> {
    let fields: Vec<_> = line.split_whitespace().collect();
    let protocol = *fields.first()?;
    if !matches!(protocol, "tcp" | "tcp6" | "udp" | "udp6") {
        return None;
    }
    let (address, port) = endpoint(fields.get(3)?)?;
    let (pid, process) = fields
        .last()
        .and_then(|field| field.split_once('/'))
        .map_or((None, None), |(pid, process)| {
            (pid.parse().ok(), Some(process.to_owned()))
        });
    Some(ListeningPort {
        protocol: protocol.into(),
        address,
        port,
        process,
        pid,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_procps_busybox_and_linux_listener_formats() {
        let row = parse_process(
            "123  1 nobody 13.7 0.5 201184 1-00:30:01 stress stress --cpu 2",
            true,
        )
        .unwrap();
        assert_eq!(row.cpu, 13.7);
        assert_eq!(row.command, "stress --cpu 2");
        assert!(!row.critical());
        assert!(
            parse_process("1 0 root init /sbin/init", false)
                .unwrap()
                .critical()
        );
        let port =
            parse_ss("tcp LISTEN 0 4096 [::]:22 [::]:* users:((\"sshd\",pid=132,fd=3))").unwrap();
        assert_eq!(port.address, "::");
        assert_eq!(port.pid, Some(132));
        assert_eq!(port.process.as_deref(), Some("sshd"));
        assert_eq!(
            parse_ss("udp UNCONN 0 0 0.0.0.0:5353 0.0.0.0:*")
                .unwrap()
                .port,
            5353
        );
        assert_eq!(
            parse_netstat("tcp6 0 0 :::8080 :::* LISTEN 35/node")
                .unwrap()
                .pid,
            Some(35)
        );
        assert_eq!(
            parse_netstat("udp 0 0 0.0.0.0:53 0.0.0.0:* -")
                .unwrap()
                .process,
            None
        );
        let mut fields = vec!["S"];
        fields.extend(std::iter::repeat_n("0", 18));
        fields.push("456");
        assert_eq!(
            start_time(&format!("123 (name with ) chars) {}", fields.join(" "))),
            Some(456)
        );
        let root = RemoteUser {
            uid: 0,
            name: "root".into(),
        };
        let alice = RemoteUser {
            uid: 1000,
            name: "alice".into(),
        };
        assert!(root.can_signal("alice"));
        assert!(root.can_signal("root"));
        assert!(alice.can_signal("alice"));
        assert!(alice.can_signal("1000"));
        assert!(!alice.can_signal("root"));
        assert!(!alice.can_signal("bob"));
        assert!(root.can_signal_uid(1000));
        assert!(alice.can_signal_uid(1000));
        assert!(!alice.can_signal_uid(0));
    }
}
