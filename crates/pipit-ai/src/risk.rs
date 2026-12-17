use pipit_core::ai_settings::CommandRisk::{Critical, High, Low, Medium};
use pipit_core::ai_settings::{AiApprovalMode, CommandRisk, McpAccessLevel, McpHeadlessMode};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Assessment {
    pub level: CommandRisk,
    pub reason: &'static str,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    Suggest,
    Ask,
    Allow,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum McpDecision {
    Deny,
    Allow,
    Ask,
    AiReview,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Approval {
    Once,
    Session,
    Denied,
    TimedOut,
    Automatic,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum McpActionKind<'a> {
    Command(&'a str),
    TerminalSend,
    SftpWrite { overwrite: bool },
    SftpManage { action: &'a str },
    FileTransfer { direction: &'a str, overwrite: bool },
    ProcessSignal { signal: &'a str },
    ContainerAction { action: &'a str },
    DesktopAct { has_system_chord: bool },
    NoteEdit,
    SessionOpen,
}

pub fn assess_mcp_action(action: McpActionKind<'_>) -> Assessment {
    match action {
        McpActionKind::Command(cmd) => classify(cmd),
        McpActionKind::SessionOpen => assessment(Low, "Open or reuse an authorized host session"),
        McpActionKind::TerminalSend => assessment(
            Medium,
            "Send raw input or control bytes to visible terminal",
        ),
        McpActionKind::SftpWrite { overwrite: true } => assessment(
            Medium,
            "Write and potentially overwrite remote file over SFTP",
        ),
        McpActionKind::SftpWrite { overwrite: false } => {
            assessment(Medium, "Create new remote file over SFTP")
        }
        McpActionKind::SftpManage { action } => match action {
            "delete" => assessment(High, "Delete remote file or directory over SFTP"),
            "chmod" => assessment(Medium, "Change remote file permissions over SFTP"),
            "rename" => assessment(Medium, "Rename or move remote path over SFTP"),
            "mkdir" => assessment(Low, "Create remote directory over SFTP"),
            _ => assessment(High, "Unknown SFTP management action"),
        },
        McpActionKind::FileTransfer {
            direction,
            overwrite,
        } => match (direction, overwrite) {
            (_, true) => assessment(Medium, "Streaming file transfer with overwrite enabled"),
            ("upload", false) => assessment(Medium, "Streaming upload from allowed local root"),
            ("download", false) => assessment(Medium, "Streaming download into allowed local root"),
            _ => assessment(High, "Unknown file transfer direction"),
        },
        McpActionKind::ProcessSignal { signal } => match signal.to_ascii_uppercase().as_str() {
            "KILL" | "SIGKILL" => assessment(High, "Forcefully terminate remote process (SIGKILL)"),
            "TERM" | "SIGTERM" | "INT" | "SIGINT" => assessment(High, "Terminate remote process"),
            "HUP" | "SIGHUP" => assessment(Medium, "Reload remote process (SIGHUP)"),
            _ => assessment(High, "Send signal to remote process"),
        },
        McpActionKind::ContainerAction { action } => match action {
            "start" => assessment(Medium, "Start remote container"),
            "restart" => assessment(Medium, "Restart remote container"),
            "stop" => assessment(High, "Stop running remote container"),
            _ => assessment(High, "Unknown container lifecycle action"),
        },
        McpActionKind::DesktopAct {
            has_system_chord: true,
        } => assessment(High, "Remote desktop input includes system keyboard chord"),
        McpActionKind::DesktopAct {
            has_system_chord: false,
        } => assessment(Medium, "Remote desktop pointer or keyboard input"),
        McpActionKind::NoteEdit => assessment(Medium, "Create or modify local workspace note"),
    }
}

impl Assessment {
    pub fn decision(self, mode: AiApprovalMode, session_approved: bool) -> Decision {
        use AiApprovalMode::*;
        match mode {
            SuggestOnly => Decision::Suggest,
            Smart if self.level == CommandRisk::Low => Decision::Allow,
            _ if session_approved && self.level == CommandRisk::Low => Decision::Allow,
            _ => Decision::Ask,
        }
    }

    pub fn mcp_decision(
        self,
        level: McpAccessLevel,
        session_approved: bool,
        is_mutating: bool,
    ) -> McpDecision {
        use McpAccessLevel::*;
        match level {
            ReadOnly => {
                if is_mutating {
                    McpDecision::Deny
                } else {
                    McpDecision::Allow
                }
            }
            AskEveryTime => {
                if !is_mutating {
                    McpDecision::Allow
                } else if session_approved && self.level == CommandRisk::Low {
                    McpDecision::Allow
                } else {
                    McpDecision::Ask
                }
            }
            AiApprove => {
                if !is_mutating || self.level == CommandRisk::Low {
                    McpDecision::Allow
                } else if self.level == CommandRisk::Critical {
                    McpDecision::Ask
                } else {
                    McpDecision::AiReview
                }
            }
            AllowAll => McpDecision::Allow,
        }
    }

    pub fn headless_decision(self, mode: McpHeadlessMode, is_mutating: bool) -> McpDecision {
        if self.level == CommandRisk::Critical {
            return McpDecision::Deny;
        }
        match mode {
            McpHeadlessMode::ReadOnly => {
                if is_mutating {
                    McpDecision::Deny
                } else {
                    McpDecision::Allow
                }
            }
            McpHeadlessMode::LowRiskCommands => {
                if !is_mutating || self.level == CommandRisk::Low {
                    McpDecision::Allow
                } else {
                    McpDecision::Deny
                }
            }
            McpHeadlessMode::AllowAll => McpDecision::Allow,
        }
    }
}

pub fn classify(command: &str) -> Assessment {
    let command = command.trim();
    if command.is_empty()
        || command.len() > 8192
        || command
            .chars()
            .any(|c| c.is_control() && !matches!(c, '\n' | '\t'))
    {
        return assessment(Critical, "Invalid or unsupported input");
    }
    let Some(segments) = parse(command) else {
        return assessment(
            Critical,
            "Shell expansion, redirection or unrecognized syntax",
        );
    };
    let mut result = assessment(Low, "Read-only diagnostic");
    for words in &segments {
        let next = assess_words(words);
        if next.level > result.level {
            result = next;
        }
    }
    if segments.len() > 1 && result.level == Low {
        return assessment(Medium, "Multiple shell commands require a review");
    }
    result
}

fn assessment(level: CommandRisk, reason: &'static str) -> Assessment {
    Assessment { level, reason }
}

fn parse(input: &str) -> Option<Vec<Vec<String>>> {
    let mut segments = Vec::new();
    let mut words = Vec::new();
    let mut word = String::new();
    let mut quote = None;
    let mut chars = input.chars().peekable();
    let mut has_word = false;
    while let Some(c) = chars.next() {
        match (quote, c) {
            (Some('\''), '\'') | (Some('"'), '"') => quote = None,
            (Some('\''), c) => word.push(c),
            (_, '$' | '\u{60}') => return None,
            (None, '\'' | '"') => {
                quote = Some(c);
                has_word = true;
            }
            (_, '\\') => {
                let escaped = chars.next()?;
                if escaped == '\n' || escaped.is_control() {
                    return None;
                }
                word.push(escaped);
                has_word = true;
            }
            (None, ' ' | '\t') => {
                if has_word {
                    words.push(std::mem::take(&mut word));
                    has_word = false;
                }
            }
            (None, ';' | '|' | '&' | '\n') => {
                if chars.peek() == Some(&c) && matches!(c, '|' | '&') {
                    chars.next();
                } else if c == '&' {
                    return None;
                }
                if has_word {
                    words.push(std::mem::take(&mut word));
                    has_word = false;
                }
                if words.is_empty() {
                    return None;
                }
                segments.push(std::mem::take(&mut words));
            }
            (None, '<' | '>' | '(' | ')' | '{' | '}' | '*' | '?' | '[' | ']' | '#' | '~') => {
                return None;
            }
            (_, c) => {
                word.push(c);
                has_word = true;
            }
        }
    }
    if quote.is_some() {
        return None;
    }
    if has_word {
        words.push(word);
    }
    if words.is_empty() {
        return None;
    }
    segments.push(words);
    Some(segments)
}

fn assess_words(words: &[String]) -> Assessment {
    let name = words[0].as_str();
    let base_name = name.rsplit(['/', '\\']).next().unwrap_or(name);
    let args = &words[1..];
    if matches!(base_name, "sudo" | "doas") {
        let nested = if args.first().is_some_and(|arg| !arg.starts_with('-')) {
            assess_words(args)
        } else {
            assessment(Critical, "Unrecognized elevation options")
        };
        return if nested.level == Critical {
            nested
        } else {
            assessment(High, "Privilege escalation")
        };
    }
    if matches!(
        base_name,
        "env" | "command" | "nohup" | "nice" | "stdbuf" | "ionice" | "time" | "timeout" | "watch"
    ) {
        let nested = unwrap_wrapper_args(base_name, args)
            .map(assess_words)
            .unwrap_or_else(|| assessment(Critical, "Unrecognized wrapper invocation"));
        return if nested.level == Critical {
            nested
        } else {
            assessment(High, "Wrapped command execution")
        };
    }
    if base_name == "xargs" {
        if let Some(nested) = unwrap_wrapper_args(base_name, args).map(assess_words)
            && nested.level == Critical
        {
            return nested;
        }
        return assessment(High, "Indirect command execution via xargs");
    }
    if base_name == "find"
        && args.iter().any(|arg| {
            matches!(
                arg.as_str(),
                "-exec" | "-execdir" | "-ok" | "-okdir" | "-delete"
            )
        })
    {
        return assessment(Critical, "Find command executes or deletes files");
    }
    let allowed_flags = match name {
        "uname" => &["-a", "-s", "-r", "-m"][..],
        "df" => &["-h", "-H", "-k", "-T"][..],
        "uptime" => &[][..],
        "whoami" => &[][..],
        "free" => &["-h", "-m"][..],
        "ps" => &["aux", "-ef", "-e", "-f"][..],
        "pwd" => &[][..],
        "hostname" => &[][..],
        _ => &[][..],
    };
    if matches!(
        name,
        "uname" | "df" | "uptime" | "whoami" | "free" | "ps" | "pwd" | "hostname"
    ) && args
        .iter()
        .all(|word| allowed_flags.contains(&word.as_str()))
    {
        return assessment(Low, "Read-only system diagnostic with known options");
    }
    if base_name == "git" && matches!(args, [arg] if arg == "status") {
        return assessment(Medium, "Repository configuration can affect this command");
    }
    if matches!(
        base_name,
        "sh" | "bash"
            | "zsh"
            | "fish"
            | "cmd"
            | "cmd.exe"
            | "powershell"
            | "pwsh"
            | "eval"
            | "exec"
            | "base64"
            | "source"
            | "."
            | "shutdown"
            | "reboot"
            | "poweroff"
            | "halt"
            | "mkfs"
            | "dd"
            | "diskpart"
            | "fdisk"
            | "iptables"
            | "nft"
            | "ufw"
    ) || base_name.starts_with("mkfs.")
        || args
            .iter()
            .any(|word| word.contains("authorized_keys") || word.contains("/etc/ssh"))
    {
        return assessment(
            Critical,
            "Shell execution, disk, host shutdown or access control",
        );
    }
    if base_name == "rm"
        && args.iter().any(|word| {
            if !word.starts_with('/') {
                return false;
            }
            let normalized = normalize_posix_path(word);
            let path = normalized.as_str();
            path == "/"
                || matches!(path, "/var" | "/home")
                || [
                    "/etc", "/usr", "/boot", "/bin", "/sbin", "/lib", "/lib64", "/System",
                    "/Library", "/root",
                ]
                .iter()
                .any(|prefix| {
                    path == *prefix
                        || path
                            .strip_prefix(prefix)
                            .is_some_and(|rest| rest.starts_with('/'))
                })
        })
    {
        return assessment(Critical, "Removal targets a system path");
    }
    if matches!(
        base_name,
        "rm" | "rmdir" | "mv" | "cp" | "chmod" | "chown" | "mount" | "umount" | "kill" | "killall"
    ) || (base_name == "git"
        && args
            .iter()
            .any(|word| matches!(word.as_str(), "reset" | "rebase" | "clean")))
    {
        return assessment(High, "Removal, overwrite or system changes");
    }
    if matches!(
        base_name,
        "ls" | "cat"
            | "stat"
            | "journalctl"
            | "head"
            | "tail"
            | "mkdir"
            | "touch"
            | "printf"
            | "echo"
            | "sleep"
            | "systemctl"
            | "git"
    ) {
        return assessment(Medium, "File access or potential state change");
    }
    assessment(High, "Command or options outside the automatic allowance")
}

fn unwrap_wrapper_args<'a>(wrapper: &str, args: &'a [String]) -> Option<&'a [String]> {
    let mut i = 0;
    let mut skipped_timeout_duration = false;
    while i < args.len() {
        let arg = args[i].as_str();
        if arg == "--" {
            i += 1;
            break;
        }
        if arg.starts_with('-') {
            let takes_value = matches!(
                (wrapper, arg),
                ("env", "-u" | "-C" | "-S" | "--unset" | "--chdir" | "--split-string")
                    | ("nice", "-n" | "--adjustment")
                    | ("timeout", "-k" | "-s" | "--kill-after" | "--signal")
                    | ("stdbuf", "-i" | "-o" | "-e")
                    | ("ionice", "-c" | "-n" | "-p" | "-P" | "-u")
                    | ("watch", "-n" | "--interval")
                    | ("xargs", "-I" | "-L" | "-n" | "-P" | "-s" | "-d" | "-E" | "-a")
            );
            i += if takes_value { 2 } else { 1 };
            continue;
        }
        if wrapper == "env" && arg.contains('=') {
            i += 1;
            continue;
        }
        if wrapper == "timeout" && !skipped_timeout_duration {
            skipped_timeout_duration = true;
            i += 1;
            continue;
        }
        break;
    }
    (i < args.len()).then(|| &args[i..])
}

fn normalize_posix_path(input: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    for segment in input.split('/') {
        match segment {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            other => parts.push(other),
        }
    }
    if parts.is_empty() {
        "/".to_string()
    } else {
        format!("/{}", parts.join("/"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mcp_access_levels_work_as_designed() {
        let low = classify("df -h");
        let med = classify("touch /tmp/a");
        let high = classify("rm -rf /var/tmp/cache");
        let crit = classify("rm -rf /");

        assert_eq!(
            low.mcp_decision(McpAccessLevel::ReadOnly, false, true),
            McpDecision::Deny
        );
        assert_eq!(
            low.mcp_decision(McpAccessLevel::ReadOnly, false, false),
            McpDecision::Allow
        );
        assert_eq!(
            low.mcp_decision(McpAccessLevel::AskEveryTime, false, true),
            McpDecision::Ask
        );
        assert_eq!(
            low.mcp_decision(McpAccessLevel::AiApprove, false, true),
            McpDecision::Allow
        );
        assert_eq!(
            med.mcp_decision(McpAccessLevel::AiApprove, false, true),
            McpDecision::AiReview
        );
        assert_eq!(
            high.mcp_decision(McpAccessLevel::AiApprove, false, true),
            McpDecision::AiReview
        );
        assert_eq!(
            crit.mcp_decision(McpAccessLevel::AiApprove, false, true),
            McpDecision::Ask
        );
        assert_eq!(
            high.mcp_decision(McpAccessLevel::AllowAll, false, true),
            McpDecision::Allow
        );
        assert_eq!(
            crit.headless_decision(McpHeadlessMode::AllowAll, true),
            McpDecision::Deny
        );
    }
}
