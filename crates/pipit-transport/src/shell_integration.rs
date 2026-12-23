use std::path::Path;

use crate::LocalPtyConfig;

const BASH_HOOKS: &str = r#"
if [[ ${PIPIT_SHELL_LOGIN-} == -l ]]; then
    # This shell uses --rcfile and is technically non-login. Report the
    # requested login semantics while loading startup files so /etc/bashrc
    # does not source /etc/profile.d a second time.
    shopt() {
        if [[ "$#" -eq 2 && "$1" == -q && "$2" == login_shell ]]; then
            return 0
        fi
        builtin shopt "$@"
    }
    [[ ! -r /etc/profile ]] || source /etc/profile
    for __pipit_profile in "$HOME/.bash_profile" "$HOME/.bash_login" "$HOME/.profile"; do
        if [[ -r $__pipit_profile ]]; then source "$__pipit_profile"; break; fi
    done
    unset -f shopt
    unset __pipit_profile
elif [[ -r $HOME/.bashrc ]]; then
    source "$HOME/.bashrc"
fi
__pipit_prompt() {
    local __pipit_status=$?
    if [[ ${__pipit_running-} == yes ]]; then
        printf '\033]133;D;%s\007' "$__pipit_status"
    fi
    __pipit_running=
    __pipit_ready=yes
    return "$__pipit_status"
}
if [[ ${BASH_VERSINFO[0]} -gt 4 || ( ${BASH_VERSINFO[0]} -eq 4 && ${BASH_VERSINFO[1]} -ge 4 ) ]]; then
    # PS0 is printed after Readline has accepted a command, just before it executes.
    PS0=$'\e]133;C\a'${PS0-}
    __pipit_prompt() {
        local __pipit_status=$?
        printf '\033]133;D;%s\007' "$__pipit_status"
        return "$__pipit_status"
    }
elif [[ -z $(trap -p DEBUG) ]]; then
    trap 'if [[ ${__pipit_ready-} == yes && $BASH_COMMAND != __pipit_prompt ]]; then
        __pipit_ready=; __pipit_running=yes; printf "\033]133;C\007"
    fi' DEBUG
fi
if [[ $(declare -p PROMPT_COMMAND 2>/dev/null) == 'declare -a '* ]]; then
    PROMPT_COMMAND=(__pipit_prompt "${PROMPT_COMMAND[@]}")
else
    PROMPT_COMMAND="__pipit_prompt${PROMPT_COMMAND:+; $PROMPT_COMMAND}"
fi
unset PIPIT_SHELL_LOGIN
PS1='\[\e]133;A\a\]'${PS1-}'\[\e]133;B\a\]'
"#;
const BASH_WRAPPER: &str = r#"PIPIT_SHELL_LOGIN=$2 exec "$0" --rcfile <(printf '%s\n' "$1") -i"#;

// Zsh has no --rcfile. Point just its first startup file at a pipe, then
// restore ZDOTDIR before loading any user configuration. No rc file is edited
// and neither the script nor any snippet data is written to disk.
const ZSH_WRAPPER: &str = r#"
root=$(command mktemp -d "${TMPDIR:-/tmp}/pipit-zsh.XXXXXXXX") || exec "$0" -i ${2:+-l}
if [[ ! -d /dev/fd ]] || ! command ln -s /dev/fd/9 "$root/.zshenv"; then
    command rmdir "$root"
    exec "$0" -i ${2:+-l}
fi
export PIPIT_ZDOTDIR_SET=${+ZDOTDIR} PIPIT_ZDOTDIR=${ZDOTDIR-}
export ZDOTDIR=$root PIPIT_BOOTSTRAP=$root
exec "$0" -i ${2:+-l} 9< <(print -r -- "$1")
"#;

const ZSH_HOOKS: &str = r#"
exec 9<&-
if [[ $ZDOTDIR == "$PIPIT_BOOTSTRAP" && -L $ZDOTDIR/.zshenv ]]; then
    command unlink "$ZDOTDIR/.zshenv"
    command rmdir "$ZDOTDIR"
fi
unset PIPIT_BOOTSTRAP
if [[ $PIPIT_ZDOTDIR_SET == 1 ]]; then
    export ZDOTDIR=$PIPIT_ZDOTDIR
else
    unset ZDOTDIR
fi
unset PIPIT_ZDOTDIR_SET PIPIT_ZDOTDIR
if [[ -r ${ZDOTDIR-$HOME}/.zshenv ]]; then
    source "${ZDOTDIR-$HOME}/.zshenv"
fi
__pipit_precmd() {
    local result=$?
    emulate -L zsh
    if [[ ${__pipit_running-} == yes ]]; then
        printf '\033]133;D;%s\007' "$result"
        unset __pipit_running
    fi
    local start=$'%{\e]133;A\a%}' end=$'%{\e]133;B\a%}'
    if [[ $PROMPT != *$end ]]; then
        PROMPT="${start}${PROMPT}${end}"
    fi
    return 0
}
__pipit_preexec() { __pipit_running=yes; printf '\033]133;C\007' }
precmd_functions+=(__pipit_precmd)
preexec_functions+=(__pipit_preexec)
"#;

const FISH_HOOKS: &str = r#"
if functions -q fish_prompt
    functions -c fish_prompt __pipit_original_prompt
    function fish_prompt
        set -l pipit_status $status
        printf '\e]133;A\a'
        __pipit_original_prompt
        printf '\e]133;B\a'
        return $pipit_status
    end
end
function __pipit_preexec --on-event fish_preexec
    printf '\e]133;C\a'
end
function __pipit_postexec --on-event fish_postexec
    set -l pipit_status $status
    printf '\e]133;D;%s\a' $pipit_status
end
"#;

impl LocalPtyConfig {
    /// Enable OSC 133 for supported interactive shells in this subprocess.
    /// The script travels through argv or an anonymous descriptor.
    pub fn with_shell_integration(mut self) -> Self {
        let shell = Path::new(&self.program)
            .file_stem()
            .and_then(|name| name.to_str());
        match shell {
            Some("bash" | "zsh") if cfg!(unix) => {
                let (flag, wrapper, hooks) = if shell == Some("zsh") {
                    ("-dfc", ZSH_WRAPPER, ZSH_HOOKS)
                } else {
                    ("-c", BASH_WRAPPER, BASH_HOOKS)
                };
                let login = if self
                    .args
                    .iter()
                    .any(|arg| matches!(arg.as_str(), "-l" | "--login"))
                {
                    "-l"
                } else {
                    ""
                };
                self.args = vec![
                    flag.into(),
                    wrapper.into(),
                    self.program.clone(),
                    hooks.into(),
                    login.into(),
                ];
            }
            Some("fish") => {
                self.args
                    .extend(["--init-command".into(), FISH_HOOKS.into()]);
            }
            _ => {}
        }
        self
    }
}

pub(crate) fn ssh_shell_command() -> String {
    let shell_quote = |text: &str| format!("'{}'", text.replace('\'', "'\\''"));
    // The login shell parsing the SSH exec request may itself be Fish.
    // Let sh parse the case expression and pass the hooks as literal arguments.
    format!(
        r#"exec sh -c 'case "${{SHELL##*/}}" in
          bash) exec "$SHELL" -c "$1" "$SHELL" "$2" -l ;;
          zsh) exec "$SHELL" -dfc "$3" "$SHELL" "$4" -l ;;
          fish) exec "$SHELL" --login --init-command "$5" ;;
          *) exec "${{SHELL:-/bin/sh}}" -i ;;
        esac' pipit {} {} {} {} {}"#,
        shell_quote(BASH_WRAPPER),
        shell_quote(BASH_HOOKS),
        shell_quote(ZSH_WRAPPER),
        shell_quote(ZSH_HOOKS),
        shell_quote(FISH_HOOKS),
    )
}

#[cfg(all(test, unix))]
mod tests {
    use std::time::Duration;

    use pipit_core::{TerminalTransport, TransportOutput};

    use super::*;

    #[tokio::test]
    async fn bash_hooks_emit_markers_and_failure_status_through_the_pty() {
        check_markers(LocalPtyConfig::command("/bin/bash", Vec::new()).with_shell_integration())
            .await;
    }

    #[tokio::test]
    async fn ssh_command_under_zsh_preserves_markers_and_failure_status() {
        if Path::new("/bin/zsh").is_file() {
            check_markers(
                LocalPtyConfig::command("/bin/zsh", vec!["-fc".into(), ssh_shell_command()])
                    .with_env("SHELL", "/bin/zsh"),
            )
            .await;
        }
    }

    #[tokio::test]
    async fn ssh_command_under_bash_preserves_login_semantics_and_shell_markers() {
        if !Path::new("/bin/bash").is_file() {
            return;
        }
        let profile = tempfile::tempdir().unwrap();
        std::fs::write(
            profile.path().join(".bash_profile"),
            "if shopt -q login_shell; then printf 'PIPIT_LOGIN_PROFILE_ONCE\\n'; else printf 'PIPIT_LOGIN_PROFILE_NONLOGIN\\n'; fi\n",
        )
        .unwrap();
        let transcript = check_markers_in_home(
            LocalPtyConfig::command("/bin/bash", vec!["-c".into(), ssh_shell_command()])
                .with_env("SHELL", "/bin/bash"),
            profile.path(),
        )
        .await;
        assert_eq!(transcript.matches("PIPIT_LOGIN_PROFILE_ONCE").count(), 1);
        assert!(!transcript.contains("PIPIT_LOGIN_PROFILE_NONLOGIN"));
    }

    async fn check_markers(config: LocalPtyConfig) {
        let profile = tempfile::tempdir().unwrap();
        check_markers_in_home(config, profile.path()).await;
    }

    async fn check_markers_in_home(config: LocalPtyConfig, home: &Path) -> String {
        let shell = crate::LocalPtyTransport::spawn(
            config
                .with_env("HOME", home.to_string_lossy())
                .with_env("ZDOTDIR", home.to_string_lossy()),
        )
        .unwrap();
        let mut output = shell.take_output_rx().unwrap();
        let mut transcript = Vec::new();
        let result = tokio::time::timeout(Duration::from_secs(5), async {
            while let Some(TransportOutput::Data(data)) = output.recv().await {
                transcript.extend_from_slice(&data);
                if transcript
                    .windows(b"\x1b]133;B\x07".len())
                    .any(|window| window == b"\x1b]133;B\x07")
                {
                    break;
                }
            }
            assert!(
                transcript
                    .windows(b"\x1b]133;A\x07".len())
                    .any(|window| window == b"\x1b]133;A\x07")
            );
            let initial = String::from_utf8_lossy(&transcript).into_owned();
            transcript.clear();
            shell.write(b"false\r").unwrap();
            while let Some(TransportOutput::Data(data)) = output.recv().await {
                transcript.extend_from_slice(&data);
                if transcript
                    .windows(b"\x1b]133;D;1\x07".len())
                    .any(|window| window == b"\x1b]133;D;1\x07")
                {
                    break;
                }
            }
            initial
        })
        .await;
        shell.close().unwrap();
        assert!(
            transcript
                .windows(b"\x1b]133;D;1\x07".len())
                .any(|w| w == b"\x1b]133;D;1\x07")
        );
        assert!(result.is_ok(), "{:?}", String::from_utf8_lossy(&transcript));
        assert!(
            transcript
                .windows(b"\x1b]133;C\x07".len())
                .any(|window| window == b"\x1b]133;C\x07")
        );
        result.expect("shell integration output timed out")
    }
}
