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
    let exe = AbsolutePathBuf::from_absolute_path_checked(path).unwrap();
    Launch::new(token, &exe, /*no_daemon*/ true)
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
    let launch = launch(TOKEN.into(), &verbatim).unwrap();
    assert_eq!(launch.executable, exe_text);
    assert!(!format!("{launch:?}").contains(TOKEN));
    assert!(windows::inspect_executable(&exe).is_some());
    let alias = dir.path().join("another name.exe");
    std::fs::hard_link(&exe, &alias)?;
    assert!(windows::inspect_executable(&exe).is_none());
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
        r"\\.\C:\codex.exe",
        r"\\?\GLOBALROOT\Device\HarddiskVolume1\codex.exe",
    ] {
        assert!(windows::executable_path(Path::new(path)).is_none());
    }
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
#[tokio::test]
async fn windows_conpty_transports_authenticated_resume_and_clear() -> color_eyre::Result<()> {
    use windows_sys::Win32::System::Console::ENABLE_PROCESSED_OUTPUT;
    use windows_sys::Win32::System::Console::ENABLE_VIRTUAL_TERMINAL_PROCESSING;
    use windows_sys::Win32::System::Console::GetConsoleMode;
    use windows_sys::Win32::System::Console::SetConsoleMode;

    const CHILD: &str = "CODEX_TEST_RESUME_CONPTY_CHILD";
    const TEST: &str =
        "app::terminal_resume::tests::windows_conpty_transports_authenticated_resume_and_clear";
    let id = ThreadId::from_string("00000000-0000-0000-0000-000000000757")?;
    let next = ThreadId::from_string("00000000-0000-0000-0000-000000000758")?;
    if let Some(exe) = std::env::var_os(CHILD) {
        use std::os::windows::io::AsRawHandle;

        assert!(crate::terminal_capabilities::can_report_program_resume());
        let handle = std::io::stdout().as_raw_handle();
        let mut mode = 0;
        // SAFETY: stdout is attached to the test-owned pseudoconsole.
        assert_ne!(unsafe { GetConsoleMode(handle, &mut mode) }, 0);
        let mode = mode | ENABLE_PROCESSED_OUTPUT | ENABLE_VIRTUAL_TERMINAL_PROCESSING;
        assert_ne!(unsafe { SetConsoleMode(handle, mode) }, 0);

        let cwd = PathUri::from_host_native_path(std::env::current_dir()?)?;
        let mut reporter = Reporter::new(launch(TOKEN.into(), Path::new(&exe)).unwrap());
        let mut out = std::io::stdout();
        reporter.publish(Some((id, &cwd)), &mut out);
        reporter.clear(&mut out);
        reporter.publish(Some((next, &cwd)), &mut out);
        return Ok(());
    }

    let dir = tempfile::tempdir()?;
    let cwd = dir.path().join("workspace & \u{6d4b}\u{8bd5}");
    std::fs::create_dir(&cwd)?;
    let exe = test_executable(dir.path())?;
    let program = std::env::current_exe()?;
    let args = ["--exact", TEST, "--nocapture"].map(str::to_owned);
    let mut env = std::env::vars_os()
        .filter_map(|(key, value)| Some((key.into_string().ok()?, value.into_string().ok()?)))
        .filter(|(key, _)| {
            ["SystemRoot", "WINDIR", "PATH", "TEMP", "TMP"]
                .iter()
                .any(|allowed| key.eq_ignore_ascii_case(allowed))
        })
        .collect::<std::collections::HashMap<_, _>>();
    env.insert(CHILD.into(), exe.to_str().unwrap().into());
    env.insert("TERM".into(), "xterm-256color".into());
    let mut spawned = codex_utils_pty::spawn_pty_process(
        program.as_os_str(),
        &args,
        &cwd,
        &env,
        /*arg0*/ &None,
        codex_utils_pty::TerminalSize {
            rows: 24,
            cols: 100,
        },
        codex_utils_pty::ChildFds::Inherited(&[]),
    )
    .await?;
    let output = tokio::time::timeout(Duration::from_secs(10), async {
        let mut output = Vec::new();
        while let Some(bytes) = spawned.stdout_rx.recv().await {
            output.extend(bytes);
        }
        output
    })
    .await;
    if output.is_err() {
        spawned.session.terminate();
    }
    let output = String::from_utf8(output?)?;
    assert_eq!(spawned.exit_rx.await?, 0, "{output}");
    assert!(!output.contains(TOKEN));
    let actions = output
        .split("\x1b]7577;")
        .skip(1)
        .map(|tail| {
            let (frame, _) = tail.split_once("\x1b\\").unwrap();
            let (body, mac) = frame.rsplit_once(":mac=").unwrap();
            assert_eq!(mac, format!("{:x}", Sha256::digest(format!("{body}:{TOKEN}"))));
            body.splitn(3, ':').nth(2).unwrap()
        })
        .collect::<Vec<_>>();
    let action = |id: ThreadId| {
        let cwd = STANDARD.encode(cwd.to_str().unwrap());
        let id = id.to_string();
        let argv = [exe.to_str().unwrap(), "resume", &id, "--no-daemon"]
            .map(|arg| STANDARD.encode(arg))
            .join(",");
        format!("argv={argv}:cwd={cwd}")
    };
    let expected = [action(id), "clear=1".to_owned(), action(next)];
    assert_eq!(actions, expected);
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
