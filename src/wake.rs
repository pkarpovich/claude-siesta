use std::fmt;
use std::os::unix::net::UnixStream;
use std::thread::sleep;
use std::time::{Duration, Instant};

use nix::sys::signal::kill;
use nix::unistd::Pid;

use crate::ccmap::{ConvId, Profile, SessionId};
use crate::hook;
use crate::log::{self, Action, LogLine};
use crate::paths::Paths;
use crate::peer::{NameSource, Peer};
use crate::resume::{self, ResumeError};
use crate::state::{self, ParkState};
use crate::transcript;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Title {
    Named,
    Unnamed,
}

#[derive(Debug)]
pub enum WakeError {
    Resume(ResumeError),
    Exited(i32),
    Timeout(Duration),
}

impl fmt::Display for WakeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            WakeError::Resume(error) => write!(f, "{error}"),
            WakeError::Exited(pid) => write!(f, "pid {pid} exited before it was reachable"),
            WakeError::Timeout(timeout) => {
                write!(f, "not reachable after {}s", timeout.as_secs())
            }
        }
    }
}

impl WakeError {
    pub fn reason(&self) -> &'static str {
        match self {
            WakeError::Resume(ResumeError::NoState(_)) => "no-state",
            WakeError::Resume(ResumeError::NoPid(_)) => "no-placeholder",
            WakeError::Resume(ResumeError::NotRunning(_)) => "placeholder-not-running",
            WakeError::Resume(ResumeError::NotPlaceholder { pid: _, command: _ }) => {
                "not-placeholder"
            }
            WakeError::Resume(ResumeError::Signal { pid: _, error: _ }) => "signal-failed",
            WakeError::Exited(_) => "exited",
            WakeError::Timeout(_) => "timeout",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Wait {
    pub timeout: Duration,
    pub poll: Duration,
}

pub const WAKE_WAIT: Wait = Wait {
    timeout: Duration::from_secs(20),
    poll: Duration::from_millis(100),
};

pub fn live_peers(paths: &Paths) -> Vec<Peer> {
    let mut peers = Vec::new();
    for profile in [Profile::Personal, Profile::Work] {
        let Ok(entries) = std::fs::read_dir(paths.claude_sessions_dir(profile)) else {
            continue;
        };
        for entry in entries {
            let Ok(entry) = entry else {
                continue;
            };
            let path = entry.path();
            if path.extension().and_then(|extension| extension.to_str()) != Some("json") {
                continue;
            }
            let Ok(text) = std::fs::read_to_string(&path) else {
                continue;
            };
            let Some(peer) = Peer::parse(&text) else {
                continue;
            };
            if !is_alive(peer.pid) {
                continue;
            }
            peers.push(peer);
        }
    }
    peers
}

pub fn parked_name(paths: &Paths, profile: Profile, conv: &ConvId) -> Option<String> {
    let path = transcript::find_transcript(paths, profile, conv)?;
    let (bytes, start) = transcript::read_tail(&path).ok()?;
    transcript::session_name(&bytes, start)
}

pub fn parked(paths: &Paths) -> Vec<(ParkState, String)> {
    let mut found = Vec::new();
    for park_state in state::list(paths) {
        let Some(name) = parked_name(paths, park_state.profile, &park_state.conv) else {
            continue;
        };
        found.push((park_state, name));
    }
    found
}

/// Resumes a parked session and returns once its claude answers as a peer under its own name.
pub fn resume_and_wait(paths: &Paths, session: &SessionId, wait: Wait) -> Result<i32, WakeError> {
    let park_state = state::read(paths, session);
    let conv = park_state
        .as_ref()
        .map(|park_state| park_state.conv.clone());
    let result = match park_state {
        Some(park_state) => signal_and_wait(paths, park_state, wait),
        None => Err(WakeError::Resume(ResumeError::NoState(session.clone()))),
    };
    let (action, reason) = match &result {
        Ok(_) => (Action::Wake, String::new()),
        Err(error) => (Action::WakeFailed, error.reason().to_string()),
    };
    let line = LogLine {
        action,
        session: Some(session.clone()),
        conv,
        idle: None,
        reason,
    };
    if let Err(error) = log::append(paths, &line) {
        eprintln!("claude-siesta: cannot write log: {error}");
    }
    result
}

fn signal_and_wait(paths: &Paths, park_state: ParkState, wait: Wait) -> Result<i32, WakeError> {
    let ParkState {
        session,
        conv,
        profile,
        parked_at: _,
        last_assistant_at: _,
        placeholder_pid: _,
    } = park_state;
    let title = match parked_name(paths, profile, &conv) {
        Some(_) => Title::Named,
        None => Title::Unnamed,
    };
    let pid = resume::signal_placeholder(paths, &session).map_err(WakeError::Resume)?;
    wait_ready(paths, profile, &conv, pid, title, wait)?;
    Ok(pid)
}

/// Waits until `pid` is registered as a peer for `conv` with a connectable socket.
///
/// Claude Code registers a resumed session first under a derived name such as `claude-siesta-69`
/// and replaces it with the transcript's name a moment later; a SendMessage by name fails in
/// between, so a session with a title is ready only once its name is no longer derived.
pub fn wait_ready(
    paths: &Paths,
    profile: Profile,
    conv: &ConvId,
    pid: i32,
    title: Title,
    wait: Wait,
) -> Result<(), WakeError> {
    let Wait { timeout, poll } = wait;
    let deadline = Instant::now() + timeout;
    loop {
        if is_ready(paths, profile, conv, pid, title) {
            return Ok(());
        }
        if !is_alive(pid) {
            return Err(WakeError::Exited(pid));
        }
        if Instant::now() >= deadline {
            return Err(WakeError::Timeout(timeout));
        }
        sleep(poll);
    }
}

fn is_ready(paths: &Paths, profile: Profile, conv: &ConvId, pid: i32, title: Title) -> bool {
    let path = paths
        .claude_sessions_dir(profile)
        .join(format!("{pid}.json"));
    let Ok(text) = std::fs::read_to_string(path) else {
        return false;
    };
    let Some(Peer {
        conv: registered,
        name_source,
        socket,
        pid: _,
        name: _,
    }) = Peer::parse(&text)
    else {
        return false;
    };
    if &registered != conv {
        return false;
    }
    match (title, name_source) {
        (Title::Named, NameSource::Derived) => return false,
        (Title::Named, NameSource::Settled) => {}
        (Title::Unnamed, NameSource::Derived) => {}
        (Title::Unnamed, NameSource::Settled) => {}
    }
    let Some(socket) = socket else {
        return false;
    };
    UnixStream::connect(socket).is_ok()
}

fn is_alive(pid: i32) -> bool {
    pid > 0 && kill(Pid::from_raw(pid), None).is_ok()
}

/// PreToolUse on SendMessage: wakes the one parked session that carries the target name.
pub fn hook_send(paths: &Paths, input: &str, wait: Wait) {
    let Some(target) = hook::send_target(input) else {
        return;
    };
    for peer in live_peers(paths) {
        if peer.name == target {
            return;
        }
    }
    let mut matches = Vec::new();
    for (park_state, name) in parked(paths) {
        if name == target {
            matches.push(park_state);
        }
    }
    let [park_state] = matches.as_slice() else {
        if matches.len() > 1 {
            eprintln!(
                "claude-siesta: {} parked sessions share this name, none woken",
                matches.len()
            );
        }
        return;
    };
    if let Err(error) = resume_and_wait(paths, &park_state.session, wait) {
        eprintln!("claude-siesta: wake failed: {error}");
    }
}

/// PostToolUse on ListAgents: the parked sessions a SendMessage by name would wake.
pub fn hook_list(paths: &Paths) -> Option<String> {
    let mut live = Vec::new();
    for peer in live_peers(paths) {
        live.push(peer.name);
    }
    let mut names = Vec::new();
    for (_, name) in parked(paths) {
        names.push(name);
    }
    let mut wakeable = Vec::new();
    for name in &names {
        if live.contains(name) {
            continue;
        }
        let mut count = 0;
        for other in &names {
            if other == name {
                count += 1;
            }
        }
        if count > 1 {
            continue;
        }
        wakeable.push(name.clone());
    }
    wakeable.sort();
    hook::list_context(&wakeable)
}

#[cfg(test)]
mod tests {
    use std::os::unix::net::UnixListener;
    use std::os::unix::process::ExitStatusExt;
    use std::path::{Path, PathBuf};
    use std::process::{Child, Command};
    use std::time::SystemTime;

    use super::*;

    const CONV: &str = "c0acdbe6-d414-4622-a394-ee560f5b2646";
    const PEER: &str = include_str!("../tests/fixtures/peer.json");
    const SEND: &str = include_str!("../tests/fixtures/hook-send.json");

    const FAST: Wait = Wait {
        timeout: Duration::from_secs(5),
        poll: Duration::from_millis(20),
    };

    fn temp_home(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("cs-wake-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn registry(pid: i32, conv: &str, name: &str, source: &str, socket: &Path) -> String {
        PEER.replace("/tmp/cc-socks/68237.sock", socket.to_str().unwrap())
            .replace("68237", &pid.to_string())
            .replace(CONV, conv)
            .replace("local_claude_env", name)
            .replace(
                r#""nameSource":"user""#,
                &format!(r#""nameSource":"{source}""#),
            )
    }

    fn write_registry(paths: &Paths, pid: i32, text: &str) {
        let dir = paths.claude_sessions_dir(Profile::Personal);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(format!("{pid}.json")), text).unwrap();
    }

    fn write_transcript(paths: &Paths, conv: &str, name: &str) {
        let dir = paths
            .transcript_root(Profile::Personal)
            .join("projects/-home-x-p");
        std::fs::create_dir_all(&dir).unwrap();
        let line = format!(r#"{{"type":"agent-name","agentName":"{name}","sessionId":"{conv}"}}"#);
        std::fs::write(dir.join(format!("{conv}.jsonl")), format!("{line}\n")).unwrap();
    }

    fn park(paths: &Paths, session: &str, conv: &str, placeholder_pid: Option<i32>) {
        state::write(
            paths,
            &ParkState {
                session: SessionId::new(session),
                conv: ConvId::new(conv),
                profile: Profile::Personal,
                parked_at: SystemTime::UNIX_EPOCH + Duration::from_secs(1_790_500_000),
                last_assistant_at: SystemTime::UNIX_EPOCH + Duration::from_secs(1_790_400_000),
                placeholder_pid,
            },
        )
        .unwrap();
    }

    fn spawn_placeholder(home: &Path) -> Child {
        let program = home.join("claude-siesta");
        if !program.exists() {
            std::os::unix::fs::symlink("/bin/sleep", &program).unwrap();
        }
        Command::new(&program).arg("60").spawn().unwrap()
    }

    fn child_pid(child: &Child) -> i32 {
        i32::try_from(child.id()).unwrap()
    }

    fn stop(mut child: Child) {
        let _ = child.kill();
        let _ = child.wait();
    }

    fn own_pid() -> i32 {
        i32::try_from(std::process::id()).unwrap()
    }

    fn send_to(name: &str) -> String {
        SEND.replace(r#""to":"glitch-dev""#, &format!(r#""to":"{name}""#))
    }

    #[test]
    fn derived_name_is_not_ready_until_the_real_name_arrives() {
        let home = temp_home("race");
        let paths = Paths::from_home(home.clone());
        let socket = home.join("s.sock");
        let _listener = UnixListener::bind(&socket).unwrap();
        let dir = paths.claude_sessions_dir(Profile::Personal);
        std::fs::create_dir_all(&dir).unwrap();
        let script = r#"sleep 0.3
printf '%s' "$DERIVED" > "$DIR/tmp" && mv "$DIR/tmp" "$DIR/$$.json"
sleep 0.4
printf '%s' "$SETTLED" > "$DIR/tmp" && mv "$DIR/tmp" "$DIR/$$.json"
sleep 30"#;
        let child = Command::new("/bin/bash")
            .arg("-c")
            .arg(script)
            .env("DIR", &dir)
            .env(
                "DERIVED",
                registry(0, CONV, "claude-siesta-69", "derived", &socket),
            )
            .env("SETTLED", registry(0, CONV, "glitch-dev", "user", &socket))
            .spawn()
            .unwrap();
        let pid = child_pid(&child);
        let started = Instant::now();
        let result = wait_ready(
            &paths,
            Profile::Personal,
            &ConvId::new(CONV),
            pid,
            Title::Named,
            FAST,
        );
        let elapsed = started.elapsed();
        stop(child);
        assert!(result.is_ok(), "{result:?}");
        assert!(
            elapsed >= Duration::from_millis(700),
            "ready after {elapsed:?}, before the name settled"
        );
    }

    #[test]
    fn settled_name_without_a_listening_socket_times_out() {
        let home = temp_home("no-socket");
        let paths = Paths::from_home(home.clone());
        let pid = own_pid();
        write_registry(
            &paths,
            pid,
            &registry(pid, CONV, "glitch-dev", "user", &home.join("s.sock")),
        );
        let wait = Wait {
            timeout: Duration::from_millis(200),
            poll: Duration::from_millis(20),
        };
        let result = wait_ready(
            &paths,
            Profile::Personal,
            &ConvId::new(CONV),
            pid,
            Title::Named,
            wait,
        );
        let Err(WakeError::Timeout(_)) = result else {
            panic!("expected Timeout, got {result:?}");
        };
    }

    #[test]
    fn registry_of_another_conversation_is_not_ready() {
        let home = temp_home("other-conv");
        let paths = Paths::from_home(home.clone());
        let socket = home.join("s.sock");
        let _listener = UnixListener::bind(&socket).unwrap();
        let pid = own_pid();
        write_registry(
            &paths,
            pid,
            &registry(pid, "another-conv", "glitch-dev", "user", &socket),
        );
        let wait = Wait {
            timeout: Duration::from_millis(200),
            poll: Duration::from_millis(20),
        };
        let result = wait_ready(
            &paths,
            Profile::Personal,
            &ConvId::new(CONV),
            pid,
            Title::Named,
            wait,
        );
        let Err(WakeError::Timeout(_)) = result else {
            panic!("expected Timeout, got {result:?}");
        };
    }

    #[test]
    fn unnamed_session_is_ready_under_its_derived_name() {
        let home = temp_home("unnamed");
        let paths = Paths::from_home(home.clone());
        let socket = home.join("s.sock");
        let _listener = UnixListener::bind(&socket).unwrap();
        let pid = own_pid();
        write_registry(
            &paths,
            pid,
            &registry(pid, CONV, "claude-siesta-69", "derived", &socket),
        );
        let result = wait_ready(
            &paths,
            Profile::Personal,
            &ConvId::new(CONV),
            pid,
            Title::Unnamed,
            FAST,
        );
        assert!(result.is_ok(), "{result:?}");
    }

    #[test]
    fn exited_process_stops_the_wait() {
        let home = temp_home("exited");
        let paths = Paths::from_home(home);
        let mut child = Command::new("/usr/bin/true").spawn().unwrap();
        let pid = child_pid(&child);
        child.wait().unwrap();
        let started = Instant::now();
        let result = wait_ready(
            &paths,
            Profile::Personal,
            &ConvId::new(CONV),
            pid,
            Title::Named,
            FAST,
        );
        let Err(WakeError::Exited(exited)) = result else {
            panic!("expected Exited, got {result:?}");
        };
        assert_eq!(exited, pid);
        assert!(started.elapsed() < Duration::from_secs(1));
    }

    #[test]
    fn live_peers_skip_dead_pids_and_read_both_profiles() {
        let home = temp_home("live-peers");
        let paths = Paths::from_home(home.clone());
        let socket = home.join("s.sock");
        let pid = own_pid();
        write_registry(&paths, pid, &registry(pid, CONV, "alive", "user", &socket));
        let mut child = Command::new("/usr/bin/true").spawn().unwrap();
        let dead = child_pid(&child);
        child.wait().unwrap();
        write_registry(&paths, dead, &registry(dead, CONV, "dead", "user", &socket));
        let work = paths.claude_sessions_dir(Profile::Work);
        std::fs::create_dir_all(&work).unwrap();
        std::fs::write(
            work.join("x.json"),
            registry(pid, CONV, "work-alive", "user", &socket),
        )
        .unwrap();
        std::fs::write(work.join("x.key"), "not a registry entry").unwrap();
        let mut names = Vec::new();
        for peer in live_peers(&paths) {
            names.push(peer.name);
        }
        names.sort();
        assert_eq!(names, vec!["alive".to_string(), "work-alive".to_string()]);
    }

    #[test]
    fn hook_send_signals_the_one_parked_session_with_that_name() {
        let home = temp_home("send-parked");
        let paths = Paths::from_home(home.clone());
        let placeholder = spawn_placeholder(&home);
        park(
            &paths,
            "A1FDE6D5-0000-0000-0000-000000000001",
            CONV,
            Some(child_pid(&placeholder)),
        );
        write_transcript(&paths, CONV, "glitch-dev");
        let mut placeholder = placeholder;
        let reaper = std::thread::spawn(move || placeholder.wait().unwrap());
        hook_send(&paths, &send_to("glitch-dev"), FAST);
        let status = reaper.join().unwrap();
        assert_eq!(status.signal(), Some(nix::libc::SIGUSR1));
        let log = std::fs::read_to_string(paths.log_file()).unwrap();
        assert!(
            log.contains(" wake-failed A1FDE6D5-0000-0000-0000-000000000001 "),
            "{log}"
        );
        assert!(log.ends_with(" exited\n"), "{log}");
        assert!(!log.contains("glitch-dev"), "{log}");
    }

    #[test]
    fn wake_log_keeps_the_conv_after_the_placeholder_removes_its_state() {
        let home = temp_home("send-state-removed");
        let paths = Paths::from_home(home.clone());
        let session = SessionId::new("A1FDE6D5-0000-0000-0000-000000000001");
        let program = home.join("claude-siesta");
        std::os::unix::fs::symlink("/bin/bash", &program).unwrap();
        let placeholder = Command::new(&program)
            .arg("-c")
            .arg(r#"trap 'rm -f "$STATE"; exit 0' USR1; while :; do sleep 0.05; done"#)
            .env("STATE", paths.state_file(&session))
            .spawn()
            .unwrap();
        park(
            &paths,
            session.as_str(),
            CONV,
            Some(child_pid(&placeholder)),
        );
        write_transcript(&paths, CONV, "glitch-dev");
        let mut placeholder = placeholder;
        let reaper = std::thread::spawn(move || placeholder.wait().unwrap());
        hook_send(&paths, &send_to("glitch-dev"), FAST);
        reaper.join().unwrap();
        assert!(!paths.state_file(&session).exists());
        let log = std::fs::read_to_string(paths.log_file()).unwrap();
        assert!(
            log.contains(&format!(" wake-failed {} {CONV} ", session.as_str())),
            "{log}"
        );
    }

    #[test]
    fn hook_send_leaves_a_live_name_alone() {
        let home = temp_home("send-live");
        let paths = Paths::from_home(home.clone());
        let pid = own_pid();
        write_registry(
            &paths,
            pid,
            &registry(pid, "live-conv", "glitch-dev", "user", &home.join("s.sock")),
        );
        let placeholder = spawn_placeholder(&home);
        park(
            &paths,
            "A1FDE6D5-0000-0000-0000-000000000001",
            CONV,
            Some(child_pid(&placeholder)),
        );
        write_transcript(&paths, CONV, "glitch-dev");
        hook_send(&paths, &send_to("glitch-dev"), FAST);
        let mut placeholder = placeholder;
        let running = placeholder.try_wait().unwrap();
        stop(placeholder);
        assert_eq!(running, None);
        assert!(!paths.log_file().exists());
    }

    #[test]
    fn hook_send_wakes_none_of_several_sessions_with_one_name() {
        let home = temp_home("send-twins");
        let paths = Paths::from_home(home.clone());
        let first = spawn_placeholder(&home);
        let second = spawn_placeholder(&home);
        park(
            &paths,
            "B0000000-0000-0000-0000-000000000001",
            "conv-1",
            Some(child_pid(&first)),
        );
        park(
            &paths,
            "B0000000-0000-0000-0000-000000000002",
            "conv-2",
            Some(child_pid(&second)),
        );
        write_transcript(&paths, "conv-1", "twin");
        write_transcript(&paths, "conv-2", "twin");
        hook_send(&paths, &send_to("twin"), FAST);
        let (mut first, mut second) = (first, second);
        let running = (first.try_wait().unwrap(), second.try_wait().unwrap());
        stop(first);
        stop(second);
        assert_eq!(running, (None, None));
        assert!(!paths.log_file().exists());
    }

    #[test]
    fn hook_send_ignores_unknown_names_and_bad_input() {
        let home = temp_home("send-unknown");
        let paths = Paths::from_home(home.clone());
        let placeholder = spawn_placeholder(&home);
        park(
            &paths,
            "A1FDE6D5-0000-0000-0000-000000000001",
            CONV,
            Some(child_pid(&placeholder)),
        );
        write_transcript(&paths, CONV, "glitch-dev");
        hook_send(&paths, &send_to("nobody"), FAST);
        hook_send(&paths, "not json", FAST);
        let mut placeholder = placeholder;
        let running = placeholder.try_wait().unwrap();
        stop(placeholder);
        assert_eq!(running, None);
        assert!(!paths.log_file().exists());
    }

    #[test]
    fn hook_list_names_the_sessions_a_send_would_wake() {
        let home = temp_home("list");
        let paths = Paths::from_home(home.clone());
        let pid = own_pid();
        write_registry(
            &paths,
            pid,
            &registry(pid, "live-conv", "auth-lead", "user", &home.join("s.sock")),
        );
        let parked_names = [
            (
                "C0000000-0000-0000-0000-000000000001",
                "conv-1",
                "glitch-dev",
            ),
            ("C0000000-0000-0000-0000-000000000002", "conv-2", "Промпты"),
            (
                "C0000000-0000-0000-0000-000000000003",
                "conv-3",
                "auth-lead",
            ),
            ("C0000000-0000-0000-0000-000000000004", "conv-4", "twin"),
            ("C0000000-0000-0000-0000-000000000005", "conv-5", "twin"),
        ];
        for (session, conv, name) in parked_names {
            park(&paths, session, conv, None);
            write_transcript(&paths, conv, name);
        }
        park(
            &paths,
            "C0000000-0000-0000-0000-000000000006",
            "conv-without-transcript",
            None,
        );
        let output = hook_list(&paths).unwrap();
        assert!(
            output.contains(r#": \"glitch-dev\", \"Промпты\"""#),
            "{output}"
        );
    }

    #[test]
    fn hook_list_without_parked_sessions_is_silent() {
        let paths = Paths::from_home(temp_home("list-empty"));
        assert_eq!(hook_list(&paths), None);
    }
}
