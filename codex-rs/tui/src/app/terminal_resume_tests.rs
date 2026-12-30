#![cfg(test)]

use super::*;
#[cfg(any(unix, windows))]
use crate::app::tests::test_thread_session;
#[cfg(any(unix, windows))]
use futures::FutureExt;
#[cfg(any(unix, windows))]
use pretty_assertions::assert_eq;

const TOKEN: &str = "test-pane-token-0123456789";

fn launch(token: String, path: &Path) -> Option<Launch> {
    Launch::new(token, path, /*no_daemon*/ true)
}

#[test]
fn restore_requires_the_default_codex_home() -> std::io::Result<()> {
    let home = tempfile::tempdir()?;
    assert!(uses_default_home(&home.path().join(".codex"), home.path()));
    assert!(!uses_default_home(&home.path().join("other"), home.path()));
    Ok(())
}

#[cfg(not(any(unix, windows)))]
#[test]
fn resume_requires_platform_executable_checks() {
    assert!(launch(TOKEN.into(), &std::env::current_exe().unwrap()).is_none());
}

#[cfg(unix)]
#[test]
fn validates_the_native_path_and_redacts_the_token() {
    use std::os::unix::ffi::OsStrExt;
    let exe = Path::new("/opt/installed cli/codex");
    for value in ["short".into(), "a".repeat(65), format!("{TOKEN}:")] {
        assert!(launch(value, exe).is_none());
    }
    assert!(launch(TOKEN.into(), Path::new("/opt/invalid\npath")).is_none());
    let invalid = std::ffi::OsStr::from_bytes(b"/opt/\xff");
    assert!(launch(TOKEN.into(), Path::new(invalid)).is_none());
    let valid = launch(TOKEN.into(), exe).unwrap();
    assert!(!format!("{valid:?}").contains(TOKEN));
}

#[cfg(windows)]
#[test]
fn windows_tests_local_exe_spelling_and_aliases() -> std::io::Result<()> {
    let dir = tempfile::tempdir()?;
    let exe = test_executable(dir.path())?;
    let exe_text = exe.to_str().unwrap();
    let verbatim = PathBuf::from(format!(r"\\?\{exe_text}"));
    let accepted = launch(TOKEN.into(), &verbatim).unwrap();
    assert_eq!(accepted.executable, exe_text);
    assert!(!format!("{accepted:?}").contains(TOKEN));
    assert!(accepted.identity.matches_wire_path(&exe));
    let different = dir.path().join("different.exe");
    std::fs::write(&different, "fixture")?;
    assert!(windows::ExecutableIdentity::capture(&verbatim, &different).is_none());
    let alias = dir.path().join("another name.exe");
    std::fs::hard_link(&exe, &alias)?;
    assert!(!accepted.identity.matches_wire_path(&exe));
    assert!(launch(TOKEN.into(), &verbatim).is_none());
    std::fs::remove_file(alias)?;

    for name in [
        "codex.cmd",
        "codex.exe:stream",
        "aux.exe",
        "codex.exe.",
        "codex.exe ",
        "unknown\n.exe",
    ] {
        assert!(windows::executable_path(&dir.path().join(name)).is_none());
    }
    for path in [
        r"C:codex.exe",
        r"\codex.exe",
        r"\\server\share\codex.exe",
        r"\\?\UNC\server\share\codex.exe",
        r"\\?\C:\literal.\codex.exe",
        r"\\.\C:\codex.exe",
        r"\\?\GLOBALROOT\Device\HarddiskVolume1\codex.exe",
    ] {
        assert!(windows::executable_path(Path::new(path)).is_none());
    }
    let long = PathBuf::from(format!(
        r"\\?\C:\{}\{}\codex.exe",
        "a".repeat(130),
        "b".repeat(130)
    ));
    assert!(launch(TOKEN.into(), &long).is_none());
    Ok(())
}

#[cfg(windows)]
#[test]
fn windows_resolved_cwd_does_not_hide_the_logical_checkout() -> anyhow::Result<()> {
    let checkout = tempfile::tempdir()?;
    let external = tempfile::tempdir()?;
    let git = checkout.path().join(".git");
    std::fs::create_dir(&git)?;
    std::fs::write(git.join("HEAD"), "ref: refs/heads/main\n")?;
    let cwd = checkout.path().join("linked-workspace");
    if let Err(err) = std::os::windows::fs::symlink_dir(external.path(), &cwd) {
        if err.raw_os_error() == Some(1314) {
            // Workstations without Developer Mode require a symlink privilege.
            return Ok(());
        }
        return Err(err.into());
    }

    let exe = test_executable(checkout.path())?;
    let mut session = confirmed_session(&cwd);
    session.permission_profile = PermissionProfile::read_only();
    Arc::make_mut(session.confirmed_permissions.as_mut().unwrap()).profile =
        session.permission_profile.clone();
    assert!(
        WriteAccess::for_session(&session)
            .unwrap()
            .allows_installation(&exe)
            .is_none()
    );
    Ok(())
}

#[cfg(windows)]
#[test]
fn windows_rejects_case_aliases_of_project_and_writable_installations() -> color_eyre::Result<()> {
    use codex_protocol::permissions::NetworkSandboxPolicy;

    let project = tempfile::tempdir()?;
    let bin = tempfile::tempdir()?;
    let sibling = bin.path().join("nested");
    std::fs::create_dir(&sibling)?;
    let exe = test_executable(&sibling)?;
    let mut session = confirmed_session(project.path());
    let profile = PermissionProfile::read_only();
    session.permission_profile = profile.clone();
    let confirmed = Arc::make_mut(session.confirmed_permissions.as_mut().unwrap());
    confirmed.profile = profile;
    let upper = PathBuf::from(sibling.to_str().unwrap().to_uppercase());
    let permissions = WriteAccess::for_session(&session).unwrap();
    assert!(permissions.allows_installation(&exe).is_some());
    assert!(
        permissions
            .allows_installation(&test_executable(project.path())?)
            .is_none()
    );

    session.permission_profile = PermissionProfile::workspace_write_with_path_uris(
        &[PathUri::from_host_native_path(&upper)?],
        NetworkSandboxPolicy::Restricted,
        /*exclude_tmpdir_env_var*/ true,
        /*exclude_slash_tmp*/ true,
    );
    assert!(
        WriteAccess::for_session(&session)
            .unwrap()
            .allows_installation(&exe)
            .is_none()
    );

    session.permission_profile = PermissionProfile::read_only();
    session
        .runtime_workspace_roots
        .push(PathUri::from_host_native_path(upper)?);
    Arc::make_mut(session.confirmed_permissions.as_mut().unwrap())
        .roots
        .clone_from(&session.runtime_workspace_roots);
    assert!(
        WriteAccess::for_session(&session)
            .unwrap()
            .allows_installation(&exe)
            .is_none()
    );
    Ok(())
}

#[cfg(any(unix, windows))]
fn confirmed_session(cwd: &Path) -> ThreadSessionState {
    let mut chat = test_thread_session(ThreadId::new(), cwd.to_owned());
    chat.runtime_workspace_roots
        .push(PathUri::from_host_native_path(cwd.join("optional")).unwrap());
    chat.confirmed_permissions = Some(Arc::new(crate::session_state::ConfirmedPermissions {
        block_directory_fork: false,
        profile: chat.permission_profile.clone(),
        active: chat.active_permission_profile.clone(),
        policy: chat.approval_policy,
        reviewer: chat.approvals_reviewer,
        cwd: chat.cwd.clone(),
        roots: chat.runtime_workspace_roots.clone(),
    }));
    chat
}

#[cfg(any(unix, windows))]
fn test_executable(dir: &Path) -> std::io::Result<PathBuf> {
    let path = dir.join(if cfg!(windows) {
        "Codex test & \u{6d4b}\u{8bd5}.exe"
    } else {
        "installed cli"
    });
    std::fs::write(&path, "fixture")?;
    dunce::canonicalize(path)
}

#[cfg(windows)]
const CONPTY_FIXTURE: &str = "app::terminal_resume::tests::windows_conpty_reporter_fixture";

#[cfg(windows)]
#[test]
fn windows_conpty_reporter_fixture() -> anyhow::Result<()> {
    use anyhow::Context as _;
    use clap::Parser as _;
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::System::Console::ENABLE_PROCESSED_OUTPUT;
    use windows_sys::Win32::System::Console::ENABLE_VIRTUAL_TERMINAL_PROCESSING;
    use windows_sys::Win32::System::Console::GetConsoleMode;
    use windows_sys::Win32::System::Console::SetConsoleMode;

    let Ok(executable) = std::env::var("CODEX_TEST_RESUME_EXE") else {
        return Ok(());
    };
    // The test binary's arg0 constructor already scrubbed the pane environment.
    // Recreate the synthetic token that main would have copied before dispatch.
    assert!(std::env::var_os(codex_arg0::TERMINAL_RESUME_TOKEN_ENV).is_none());
    assert!(std::env::var_os("PROGRAM_RESUME_TOKEN").is_none());
    let attempt = std::env::var("CODEX_TEST_RESUME_ATTEMPT")?;
    let id = ThreadId::from_string(&std::env::var("CODEX_TEST_RESUME_ID")?)?;
    let mode = std::env::var("CODEX_TEST_RESUME_MODE").unwrap_or_default();
    let token = format!("{TOKEN}{mode}-{attempt}");
    let mut cli = crate::Cli::try_parse_from(
        ["codex"]
            .into_iter()
            .chain((!mode.is_empty()).then_some(mode.as_str())),
    )?;
    cli.configure_terminal_resume(Some(token), Some(Path::new(&executable)));
    let mut reporter = Reporter::new(cli.terminal_resume.context("no ConPTY reporter")?);
    let mut out = std::io::stdout();
    let handle = out.as_raw_handle();
    let mut mode = 0;
    // SAFETY: stdout is attached to the test-owned pseudoconsole.
    assert_ne!(unsafe { GetConsoleMode(handle, &mut mode) }, 0);
    let mode = mode | ENABLE_PROCESSED_OUTPUT | ENABLE_VIRTUAL_TERMINAL_PROCESSING;
    assert_ne!(unsafe { SetConsoleMode(handle, mode) }, 0);

    let cwd = PathUri::from_host_native_path(std::env::current_dir()?)?;
    reporter.publish(Some((id, &cwd)), &mut out);
    if std::env::var_os("CODEX_TEST_RESUME_QUIT").is_none() {
        // A lost pane has no opportunity to send a graceful clear.
        loop {
            std::thread::park();
        }
    }
    reporter.clear(&mut out);
    Ok(())
}

#[cfg(windows)]
#[tokio::test]
async fn windows_conpty_recovery_registers_again_with_each_pane_token() -> anyhow::Result<()> {
    use anyhow::Context as _;
    use anyhow::ensure;
    use codex_utils_pty::ChildFds;
    use codex_utils_pty::TerminalSize;

    let dir = tempfile::tempdir()?;
    let cwd = dir.path().join("workspace ' & \u{6d4b}\u{8bd5}");
    std::fs::create_dir(&cwd)?;
    let cwd = dunce::canonicalize(cwd)?;
    let exe = test_executable(dir.path())?;
    let program = std::env::current_exe()?;
    let args = ["--exact", CONPTY_FIXTURE, "--nocapture"].map(str::to_owned);
    let mut env = std::env::vars_os()
        .filter_map(|(key, value)| Some((key.into_string().ok()?, value.into_string().ok()?)))
        .filter(|(key, _)| {
            ["SystemRoot", "WINDIR", "PATH", "TEMP", "TMP"]
                .iter()
                .any(|allowed| key.eq_ignore_ascii_case(allowed))
        })
        .collect::<std::collections::HashMap<_, _>>();
    env.insert("TERM".into(), "xterm-256color".into());

    for backend in ["", "--no-daemon"] {
        let id = ThreadId::new().to_string();
        let initial = [exe.to_str().unwrap(), "resume", &id]
            .into_iter()
            .chain((!backend.is_empty()).then_some(backend))
            .map(str::to_owned)
            .collect::<Vec<_>>();
        let mut replay = initial.clone();
        for attempt in 0..3 {
            let quit = attempt == 2;
            let token = format!("{TOKEN}{backend}-{attempt}");
            let wire = &replay[0];
            env.insert("CODEX_TEST_RESUME_EXE".into(), format!(r"\\?\{wire}"));
            env.insert("CODEX_TEST_RESUME_ID".into(), replay[2].clone());
            env.insert(
                "CODEX_TEST_RESUME_MODE".into(),
                replay.get(3).cloned().unwrap_or_default(),
            );
            env.insert(codex_arg0::TERMINAL_RESUME_TOKEN_ENV.into(), token.clone());
            env.insert("PROGRAM_RESUME_TOKEN".into(), "legacy-test-token".into());
            env.insert("CODEX_TEST_RESUME_ATTEMPT".into(), attempt.to_string());
            if quit {
                env.insert("CODEX_TEST_RESUME_QUIT".into(), "1".into());
            } else {
                env.remove("CODEX_TEST_RESUME_QUIT");
            }

            let mut child = codex_utils_pty::spawn_pty_process(
                program.as_os_str(),
                &args,
                &cwd,
                &env,
                /*arg0*/ &None,
                TerminalSize::default(),
                ChildFds::Inherited(&[]),
            )
            .await?;
            let captured = tokio::time::timeout(Duration::from_secs(15), async {
                let wanted = if quit { 2 } else { 1 };
                let mut output = Vec::new();
                while let Some(bytes) = child.stdout_rx.recv().await {
                    output.extend(bytes);
                    let rendered = String::from_utf8_lossy(&output);
                    ensure!(
                        !rendered.contains(&token),
                        "pane token reached the terminal"
                    );
                    let frames = rendered
                        .split("\x1b]7577;")
                        .skip(1)
                        .filter_map(|tail| tail.split_once("\x1b\\").map(|(frame, _)| frame))
                        .collect::<Vec<_>>();
                    if frames.len() < wanted {
                        continue;
                    }
                    ensure!(frames.len() == wanted, "unexpected resume frame count");
                    return frames
                        .into_iter()
                        .map(|frame| {
                            let (body, mac) = frame.rsplit_once(":mac=").context("missing MAC")?;
                            let digest = Sha256::digest(format!("{body}:{token}"));
                            ensure!(mac == format!("{digest:x}"), "wrong pane MAC");
                            let (pid, remainder) =
                                body.split_once(":time=").context("missing time")?;
                            let pid = pid.strip_prefix("pid=").context("missing PID")?;
                            ensure!(pid.parse::<u32>()? > 0);
                            let (_, action) =
                                remainder.split_once(':').context("missing action")?;
                            Ok(action.to_owned())
                        })
                        .collect::<anyhow::Result<Vec<_>>>();
                }
                anyhow::bail!(
                    "ConPTY closed before reporting: {}",
                    String::from_utf8_lossy(&output)
                )
            })
            .await;
            if !quit || !matches!(captured, Ok(Ok(_))) {
                child.session.terminate();
            }
            let actions = captured.context("ConPTY timed out waiting for OSC 7577")??;
            let (argv, reported_cwd) = actions[0]
                .strip_prefix("argv=")
                .and_then(|action| action.split_once(":cwd="))
                .context("missing argv or cwd")?;
            replay = argv
                .split(',')
                .map(|arg| Ok(String::from_utf8(STANDARD.decode(arg)?)?))
                .collect::<anyhow::Result<Vec<_>>>()?;
            assert_eq!(replay, initial);
            assert_eq!(
                STANDARD.decode(reported_cwd)?,
                cwd.to_str().unwrap().as_bytes()
            );
            if quit {
                assert_eq!(actions.get(1).map(String::as_str), Some("clear=1"));
            }
            let exit = tokio::time::timeout(Duration::from_secs(5), &mut child.exit_rx).await;
            if exit.is_err() {
                child.session.terminate();
            }
            if quit {
                assert_eq!(exit??, 0);
            } else {
                assert_ne!(exit??, 0, "test pane should end abruptly");
            }
        }
    }
    Ok(())
}

#[cfg(any(unix, windows))]
#[tokio::test]
async fn fresh_reporters_register_the_same_saved_idle_thread() -> color_eyre::Result<()> {
    let project = tempfile::tempdir()?;
    let bin = tempfile::tempdir()?;
    let exe = test_executable(bin.path())?;
    let mut app = crate::app::test_support::make_test_app().await;
    let mut session = confirmed_session(project.path());
    let id = session.thread_id.to_string();
    let cwd = session.cwd.to_abs_path()?;
    let cwd = report_path(cwd.as_path())
        .map(|path| format!(":cwd={}", STANDARD.encode(path)))
        .unwrap_or_default();
    let rollout = project.path().join("saved.jsonl");
    std::fs::write(&rollout, "saved thread fixture\n")?;
    session.rollout_path = Some(rollout);
    app.enqueue_primary_thread_session(session, Vec::new())
        .await?;
    assert!(!app.chat_widget.has_persistable_activity());

    let authenticate = |output: &[u8], token: &str, expected_action: &str| {
        let output = std::str::from_utf8(output).unwrap();
        assert_eq!(output.matches("\x1b]7577;").count(), 1);
        assert!(!output.contains(token));
        let frame = output
            .strip_prefix("\x1b]7577;")
            .and_then(|frame| frame.strip_suffix("\x1b\\"))
            .unwrap();
        let (body, mac) = frame.rsplit_once(":mac=").unwrap();
        assert_eq!(
            mac,
            format!("{:x}", Sha256::digest(format!("{body}:{token}")))
        );
        let pid = format!("pid={}:time=", std::process::id());
        let (time, action) = body
            .strip_prefix(pid.as_str())
            .unwrap()
            .split_once(':')
            .unwrap();
        assert!(time.parse::<i64>().unwrap() > 0);
        assert_eq!(action, expected_action);
    };

    // The same saved thread stays idle across both CLI modes and both pane credentials.
    for no_daemon in [false, true] {
        let argv = [exe.to_str().unwrap(), "resume", &id]
            .into_iter()
            .chain(no_daemon.then_some("--no-daemon"))
            .map(|arg| STANDARD.encode(arg))
            .collect::<Vec<_>>()
            .join(",");
        let expected_set = format!("argv={argv}{cwd}");
        for attempt in 0..2 {
            let token = format!("{TOKEN}-{no_daemon}-{attempt}");
            let mut reporter = Reporter::new(Launch::new(token.clone(), &exe, no_daemon).unwrap());
            let mut output = Vec::new();

            reporter.update_from_app(&app, &mut output).await;
            assert!(output.is_empty());
            assert_eq!(
                tokio::time::timeout(Duration::from_secs(10), reporter.check_save()).await?,
                Some(())
            );
            assert!(
                reporter.eligible,
                "the unchanged saved idle thread is eligible"
            );
            reporter.update_from_app(&app, &mut output).await;
            authenticate(&output, &token, &expected_set);

            output.clear();
            reporter.update_from_app(&app, &mut output).await;
            assert!(output.is_empty());
            reporter.clear(&mut output);
            authenticate(&output, &token, "clear=1");

            output.clear();
            reporter.clear(&mut output);
            assert!(output.is_empty());
        }
    }
    assert!(!app.chat_widget.has_persistable_activity());
    Ok(())
}

#[cfg(any(unix, windows))]
#[tokio::test]
async fn saved_chat_switch_handoff_and_clear() -> std::io::Result<()> {
    let dir = tempfile::tempdir()?;
    let mut chat = test_thread_session(ThreadId::new(), dir.path().to_owned());
    let path = dir.path().join("first");
    chat.rollout_path = Some(path.clone());
    std::fs::write(&path, "")?;
    let bin = tempfile::tempdir()?;
    let exe = test_executable(bin.path())?;
    let mut reporter = Reporter::new(launch(TOKEN.into(), &exe).unwrap());
    let mut output = Vec::new();
    let take = |buf: &mut Vec<u8>| String::from_utf8(std::mem::take(buf)).unwrap();
    reporter.update(Some(&chat), /*has_activity*/ false, &mut output);
    reporter.check_save().await.unwrap();
    reporter.update(Some(&chat), /*has_activity*/ true, &mut output);
    assert!(output.is_empty());
    std::fs::write(&path, "saved")?;
    reporter.check_save().await.unwrap();
    reporter.update(Some(&chat), /*has_activity*/ true, &mut output);
    let first = take(&mut output);
    let id = chat.thread_id.to_string();
    let argv = [exe.to_str().unwrap(), "resume", &id, "--no-daemon"]
        .map(|arg| STANDARD.encode(arg))
        .join(",");
    assert!(first.contains(&format!(":argv={argv}:cwd=")));
    reporter.update(Some(&chat), /*has_activity*/ false, &mut output);
    assert!(output.is_empty());
    let moved = dir.path().join("new project");
    std::fs::create_dir(&moved)?;
    chat.cwd = PathUri::from_host_native_path(&moved)?;
    reporter.update(Some(&chat), /*has_activity*/ false, &mut output);
    assert!(take(&mut output).contains(&STANDARD.encode(moved.to_str().unwrap())));

    // If the directory cannot be represented, the command still identifies the chat.
    let flag = STANDARD.encode("--no-daemon");
    let lossy_cwd = if cfg!(windows) { "NUL" } else { "line\nbreak" };
    for name in [lossy_cwd.to_owned(), "x".repeat(MAX_REPORT_BYTES)] {
        chat.cwd = PathUri::from_host_native_path(dir.path().join(name))?;
        reporter.publish(Some((chat.thread_id, &chat.cwd)), &mut output);
        assert!(output.len() <= MAX_REPORT_BYTES);
        assert!(take(&mut output).contains(&format!(",{flag}:mac=")));
    }

    // Clear the old record immediately, then publish the new one once saved.
    let mut next = test_thread_session(ThreadId::new(), dir.path().to_owned());
    let path = dir.path().join("second");
    next.rollout_path = Some(path.clone());
    reporter.update(Some(&next), /*has_activity*/ false, &mut output);
    assert!(take(&mut output).contains(":clear=1:"));
    std::fs::write(path, "saved")?;
    reporter.check_save().await.unwrap();
    reporter.update(Some(&next), /*has_activity*/ false, &mut &mut [][..]);
    reporter.update(Some(&next), /*has_activity*/ false, &mut output);
    let next_id = STANDARD.encode(next.thread_id.to_string());
    assert!(take(&mut output).contains(&next_id));
    reporter.invalidate();
    reporter.update(Some(&next), /*has_activity*/ false, &mut output);
    reporter.check_save().await.unwrap();
    reporter.update(Some(&next), /*has_activity*/ false, &mut output);
    assert!(take(&mut output).contains(&next_id));
    reporter.clear(&mut output);
    assert!(take(&mut output).contains(":clear=1:"));
    reporter.clear(&mut output);
    assert!(output.is_empty());
    Ok(())
}

#[cfg(any(unix, windows))]
#[tokio::test]
async fn background_side_grants_withdraw_and_recheck_the_parent_record() -> color_eyre::Result<()> {
    use crate::app::side::SideThreadState;
    use codex_protocol::permissions::NetworkSandboxPolicy;

    let project = tempfile::tempdir()?;
    let bin = tempfile::tempdir()?;
    let exe = test_executable(bin.path())?;
    let mut reporter = Reporter::new(launch(TOKEN.into(), &exe).unwrap());
    let mut app = crate::app::test_support::make_test_app().await;
    let mut parent = confirmed_session(project.path());
    let id = parent.thread_id;
    let rollout = project.path().join("saved");
    std::fs::write(&rollout, "saved")?;
    parent.rollout_path = Some(rollout);
    app.enqueue_primary_thread_session(parent, Vec::new())
        .await?;

    let mut side = confirmed_session(project.path());
    let child = side.thread_id;
    app.threads
        .side_threads
        .insert(child, SideThreadState::new(id));
    let store = app.ensure_thread_channel(child).store.clone();
    let read = PermissionProfile::read_only();
    let grant = PermissionProfile::workspace_write_with_path_uris(
        &[PathUri::from_host_native_path(bin.path())?],
        NetworkSandboxPolicy::Restricted,
        /*exclude_tmpdir_env_var*/ true,
        /*exclude_slash_tmp*/ true,
    );
    let parent_id = STANDARD.encode(id.to_string());
    // The parent stays ineligible from the first local edit until both profiles are safe.
    for (local, server, action) in [
        (&read, &read, parent_id.as_str()),
        (&grant, &read, ":clear=1:"),
        (&grant, &grant, ""),
        (&read, &grant, ""),
        (&read, &read, parent_id.as_str()),
    ] {
        side.permission_profile.clone_from(local);
        Arc::make_mut(side.confirmed_permissions.as_mut().unwrap())
            .profile
            .clone_from(server);
        store.lock().await.session = Some(side.clone());
        let mut output = Vec::new();
        if local == &read && server == &read {
            for thread in [id, child] {
                let channel = app.ensure_thread_channel(thread).store.clone();
                channel.lock().await.set_active_turn_id("running".into());
                reporter.update_from_app(&app, &mut output).await;
                assert_eq!(reporter.check_save().await, None);
                channel.lock().await.clear_active_turn_id();
            }
        }
        reporter.update_from_app(&app, &mut output).await;
        reporter.check_save().await.unwrap();
        reporter.update_from_app(&app, &mut output).await;
        let frame = std::str::from_utf8(&output)?;
        if action.is_empty() {
            assert!(frame.is_empty());
        } else {
            assert_eq!(frame.matches("\x1b]7577;").count(), 1);
            assert!(frame.contains(action));
        }
    }
    assert_eq!(app.current_displayed_thread_id(), Some(id));
    let mut output = Vec::new();
    let mut update = Box::pin(reporter.update_from_app(&app, &mut output));
    {
        let _busy = app.root_channel().unwrap().store.try_lock().unwrap();
        assert!(update.as_mut().now_or_never().is_none());
    }
    update.await;
    assert!(output.is_empty());

    app.ensure_thread_channel(child).mark_replay_only();
    reporter.update_from_app(&app, &mut output).await;
    assert!(std::str::from_utf8(&output)?.contains(":clear=1:"));
    assert_eq!(reporter.check_save().await, None);
    Ok(())
}
