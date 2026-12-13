#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PaneAfterExit {
    Shell,
    Closes,
}

/// What a pane holds once claude exits, judged from the command line of claude's parent.
///
/// Only a login or interactive fish, and fish running agterm's Live payload that ends by
/// exec'ing an interactive fish, leave a shell behind. Anything else, a `--command`
/// session's payload included, ends with claude and closes the pane.
pub fn pane_after_exit(parent_command: &str) -> PaneAfterExit {
    let command = parent_command.trim();
    if command == "-fish" {
        return PaneAfterExit::Shell;
    }
    let Some((program, arguments)) = command.split_once(' ') else {
        return PaneAfterExit::Closes;
    };
    if !program.ends_with("/fish") {
        return PaneAfterExit::Closes;
    }
    if arguments == "-il" {
        return PaneAfterExit::Shell;
    }
    if ends_by_exec_interactive_fish(arguments) {
        return PaneAfterExit::Shell;
    }
    PaneAfterExit::Closes
}

fn ends_by_exec_interactive_fish(script: &str) -> bool {
    let Some((_, last)) = script.rsplit_once("; exec ") else {
        return false;
    };
    let Some(program) = last.strip_suffix(" -il") else {
        return false;
    };
    let Some(program) = program.strip_prefix('\'') else {
        return false;
    };
    let Some(program) = program.strip_suffix('\'') else {
        return false;
    };
    program.ends_with("/fish")
}

#[cfg(test)]
mod tests {
    use super::*;

    const RESTORED: &str = include_str!("../tests/fixtures/parent-restored.txt");
    const COMMAND: &str = r"/opt/homebrew/bin/fish -lic builtin status job-control full; builtin eval 'zsh -lc \'claude --model haiku\''";

    #[test]
    fn login_fish_keeps_a_shell() {
        assert_eq!(pane_after_exit("-fish"), PaneAfterExit::Shell);
    }

    #[test]
    fn interactive_fish_keeps_a_shell() {
        assert_eq!(
            pane_after_exit("/opt/homebrew/bin/fish -il\n"),
            PaneAfterExit::Shell
        );
    }

    #[test]
    fn live_restore_payload_keeps_a_shell() {
        assert_eq!(pane_after_exit(RESTORED), PaneAfterExit::Shell);
    }

    #[test]
    fn live_command_payload_closes() {
        assert_eq!(pane_after_exit(COMMAND), PaneAfterExit::Closes);
    }

    #[test]
    fn payload_ending_in_another_program_closes() {
        assert_eq!(
            pane_after_exit(
                "/opt/homebrew/bin/fish -lic builtin eval 'claude'; exec '/usr/bin/vim' -il"
            ),
            PaneAfterExit::Closes
        );
    }

    #[test]
    fn non_fish_parent_closes() {
        assert_eq!(
            pane_after_exit("zsh -lc claude --model haiku"),
            PaneAfterExit::Closes
        );
        assert_eq!(
            pane_after_exit(
                "/Applications/agterm.app/Contents/MacOS/zmx attach --detached agterm-x"
            ),
            PaneAfterExit::Closes
        );
    }

    #[test]
    fn empty_parent_closes() {
        assert_eq!(pane_after_exit(""), PaneAfterExit::Closes);
    }
}
