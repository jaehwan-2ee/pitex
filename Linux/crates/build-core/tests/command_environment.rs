use build_core::*;

#[test]
fn environment_keys_follow_native_rules() {
    for (key, valid) in [("PATH", true), ("=C:", cfg!(windows)), ("BAD=KEY", false), ("=C:=BAD", false), ("", false), ("BAD\0KEY", false)] {
        let policy = EnvironmentPolicy::Replace([(key.into(), "value".into())].into_iter().collect());
        assert_eq!(policy.validated().is_ok(), valid, "{key:?}");
    }
}

#[cfg(windows)]
#[test]
fn windows_batch_preserves_paths_arguments_and_drive_environment() {
    let root = std::env::temp_dir().join(format!("pitex runner's & test {}", std::process::id()));
    std::fs::create_dir_all(&root).unwrap();
    let script = root.join("test command.cmd");
    std::fs::write(&script, "@echo off\r\nif \"%~1\"==\"space's & value\" (echo ok) else (exit /b 3)\r\n").unwrap();
    let plan = DirectCommandPlan::new(
        script.to_string_lossy(), vec!["space's & value".into()],
        WorkingDirectoryPolicy::ProjectRoot,
        EnvironmentPolicy::Inherit { overrides: [("=C:".into(), "C:\\".into())].into_iter().collect() },
    ).unwrap();
    let result = ProcessRunner::default().run(&plan, &root, None, Some(std::time::Duration::from_secs(10)), None, None).unwrap();
    std::fs::remove_dir_all(&root).unwrap();
    assert_eq!(result.termination, ProcessTermination::Exited { code: 0 }, "{}", String::from_utf8_lossy(&result.standard_error));
    assert_eq!(String::from_utf8_lossy(&result.standard_output).trim(), "ok");
}

#[cfg(unix)]
#[test]
fn non_utf8_environment_variable_does_not_panic_process_runner() {
    use std::ffi::OsString;
    use std::os::unix::ffi::OsStringExt;

    let key = "PITEX_R6_51_NON_UTF8";
    let bad = OsString::from_vec(b"/tmp/caf\xe9".to_vec());
    std::env::set_var(key, &bad);
    let plan = DirectCommandPlan::new(
        "/bin/echo",
        vec!["ok".into()],
        WorkingDirectoryPolicy::ProjectRoot,
        EnvironmentPolicy::Inherit {
            overrides: Default::default(),
        },
    )
    .unwrap();
    let result = ProcessRunner::default().run(
        &plan,
        &std::env::temp_dir(),
        None,
        Some(std::time::Duration::from_secs(5)),
        None,
        None,
    );
    std::env::remove_var(key);
    let result = result.expect("ProcessRunner must not panic on non-UTF-8 env vars");
    assert_eq!(result.termination, ProcessTermination::Exited { code: 0 });
    assert_eq!(String::from_utf8_lossy(&result.standard_output).trim(), "ok");
}

/// R9W-02: a process started from Explorer spells the variable `Path`; a
/// bare program name must still resolve through it (and `PathExt`).
#[cfg(windows)]
#[test]
fn windows_bare_name_resolves_through_path_in_any_case() {
    let system_root = std::env::var("SystemRoot").unwrap();
    let environment = [
        ("Path".to_string(), format!("{system_root}\\System32")),
        ("PathExt".to_string(), ".EXE".to_string()),
        ("SystemRoot".to_string(), system_root),
    ];
    let plan = DirectCommandPlan::new(
        "hostname",
        Vec::new(),
        WorkingDirectoryPolicy::ProjectRoot,
        EnvironmentPolicy::Replace(environment.into_iter().collect()),
    )
    .unwrap();
    let result = ProcessRunner::default()
        .run(&plan, &std::env::temp_dir(), None, Some(std::time::Duration::from_secs(10)), None, None)
        .unwrap();
    assert_eq!(result.termination, ProcessTermination::Exited { code: 0 });
}

/// R9W-05: a custom command with quotes reaches `cmd.exe` as typed, so a
/// quoted name with a space stays one argument.
#[cfg(windows)]
#[test]
fn windows_cmd_login_shell_keeps_quoted_arguments() {
    let root = std::env::temp_dir().join(format!("pitex cmd quotes {}", std::process::id()));
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("my paper.tex"), "x").unwrap();
    let authority = ShellAuthority::new(ShellAuthoritySource::UserConfiguration, true, "test").unwrap();
    let plan = LoginShellCommandPlan::new(
        "cmd.exe",
        r#"if exist "my paper.tex" (echo found) else (echo missing)"#,
        WorkingDirectoryPolicy::ProjectRoot,
        EnvironmentPolicy::Inherit { overrides: Default::default() },
        authority,
    )
    .unwrap();
    let result = ProcessRunner::default()
        .run_login_shell(&plan, &root, None, Some(std::time::Duration::from_secs(10)), None, None)
        .unwrap();
    std::fs::remove_dir_all(&root).unwrap();
    assert_eq!(result.termination, ProcessTermination::Exited { code: 0 }, "{}", String::from_utf8_lossy(&result.standard_error));
    assert_eq!(String::from_utf8_lossy(&result.standard_output).trim(), "found");
}

/// An empty PATH entry names no folder on Windows: Format Document must not
/// run a program that lies beside the document. A `.` still names it.
#[cfg(windows)]
#[test]
fn windows_empty_path_entry_is_not_the_working_directory() {
    let root = std::env::temp_dir().join(format!("pitex empty path {}", std::process::id()));
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("tex-fmt.bat"), "@echo off\r\necho planted\r\n").unwrap();
    let system = format!("{}\\System32", std::env::var("SystemRoot").unwrap());
    let format = |path: String| {
        let overrides = [("PATH".to_string(), path)].into_iter().collect();
        writing_tools::format("text\n", &root.join("main.tex"), &EnvironmentPolicy::Inherit { overrides })
    };
    let found: Vec<_> = [
        system.clone(),
        format!("{system};"),
        format!(";{system}"),
        format!("{system};;{system}"),
        format!("{system};\"\""),
        format!("{system};."),
        format!("{system};;\"{}\"", root.display()),
    ]
    .map(format)
    .into();
    std::fs::remove_dir_all(&root).unwrap();
    let missing = Err(writing_tools::WritingToolFailure::NotInstalled);
    assert_eq!(found[..5], vec![missing; 5]);
    assert_eq!(found[5..], [Ok("planted\n".to_string()), Ok("planted\n".to_string())]);
}

/// On Unix an empty entry is the working directory, as for execvp.
#[cfg(unix)]
#[test]
fn unix_empty_path_entry_is_the_working_directory() {
    let plan = DirectCommandPlan::new(
        "echo",
        vec!["ok".into()],
        WorkingDirectoryPolicy::ProjectRoot,
        EnvironmentPolicy::Replace([("PATH".to_string(), "/nonexistent:".to_string())].into_iter().collect()),
    )
    .unwrap();
    let result = ProcessRunner::default()
        .run(&plan, std::path::Path::new("/bin"), None, Some(std::time::Duration::from_secs(10)), None, None)
        .unwrap();
    assert_eq!(String::from_utf8_lossy(&result.standard_output).trim(), "ok");
}
