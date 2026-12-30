use std::{env, ffi::OsStr, fs, os::unix::fs::PermissionsExt, path::Path, process::Command};

use anyhow::{Context, Result, ensure};

/// Re-run exactly one test with a private HOME, registry and Git configuration.
/// Tests needing Node supply PATH; the others use only system executables.
pub fn isolated(
    cwd: &str,
    path: impl AsRef<OsStr>,
    test: impl FnOnce(&Path) -> Result<()>,
) -> Result<()> {
    const CHILD: &str = "ORBITA_TEST_HOME";
    let thread = std::thread::current();
    let name = thread.name().context("libtest name")?;
    if let Some(dir) = env::var_os(CHILD) {
        let home = Path::new(&dir);
        ensure!(env::home_dir().as_deref() == Some(home) && env::current_dir()? == home.join(cwd));
        test(home)?;
        fs::write(home.join("passed"), name)?;
        return Ok(());
    }

    let temp = tempfile::tempdir()?;
    let home = temp.path().canonicalize()?;
    fs::create_dir_all(home.join(cwd))?;
    for binary in ["pi", "gh"] {
        let file = home.join(binary);
        fs::write(
            &file,
            "#!/bin/sh\necho \"$0\" >> \"$HOME/attempts\"\nexit 99\n",
        )?;
        fs::set_permissions(file, fs::Permissions::from_mode(0o700))?;
    }
    let path = env::join_paths(std::iter::once(home.clone()).chain(env::split_paths(&path)))?;
    let output = Command::new(env::current_exe()?)
        .args(["--exact", name, "--nocapture"])
        .current_dir(home.join(cwd))
        .env_clear()
        .env(CHILD, &home)
        .env("HOME", &home)
        .env("PATH", path)
        .env("USER", "fixture")
        .env("LANG", "en_US.UTF-8")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("PI_OFFLINE", "1")
        .output()?;
    ensure!(output.status.success(), "{name}: {output:?}");
    assert_eq!(fs::read_to_string(home.join("passed"))?, name);
    assert!(!home.join("attempts").exists());
    Ok(())
}
