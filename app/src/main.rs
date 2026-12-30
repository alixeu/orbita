mod avatars;
mod desktop;
mod library;
mod model;
mod trace;

use anyhow::{Context, Result};
use model::Model;
use std::{
    env,
    ffi::OsString,
    fs,
    path::{Path, PathBuf},
};

use orbita_app::engine::provider::bundle_bin;

fn finder_path(home: &std::path::Path) -> Result<()> {
    let mut paths: Vec<_> = bundle_bin(&env::current_exe()?)?.into_iter().collect();
    paths.extend(
        env::split_paths(&env::var_os("PATH").unwrap_or_default()).filter(|p| p.is_absolute()),
    );
    for system in ["/usr/bin", "/bin", "/usr/sbin", "/sbin"] {
        if !paths.iter().any(|path| path == Path::new(system)) {
            paths.push(PathBuf::from(system));
        }
    }
    paths.extend([
        PathBuf::from("/opt/homebrew/bin"),
        PathBuf::from("/usr/local/bin"),
        home.join(".local/bin"),
        home.join(".cargo/bin"),
    ]);
    if let Ok(nodes) = fs::read_dir(home.join(".nvm/versions/node")) {
        let mut bins: Vec<_> = nodes
            .flatten()
            .map(|e| e.path().join("bin"))
            .filter(|b| b.join("pi").is_file())
            .collect();
        bins.sort_by_cached_key(|dir| {
            dir.parent()
                .and_then(|p| p.file_name())
                .unwrap_or_default()
                .to_string_lossy()
                .trim_start_matches('v')
                .split('.')
                .filter_map(|v| v.parse::<u32>().ok())
                .collect::<Vec<_>>()
        });
        paths.extend(bins.into_iter().rev());
    }
    // Called during single-threaded startup, before AppKit or any worker exists.
    unsafe { env::set_var("PATH", env::join_paths(paths)?) };
    Ok(())
}

fn startup_check_requested(args: impl Iterator<Item = OsString>) -> Result<bool> {
    let args: Vec<_> = args.collect();
    if args.len() == 1 && args[0] == "--check-startup" {
        return Ok(true);
    }
    anyhow::ensure!(
        !args
            .iter()
            .any(|arg| arg.as_encoded_bytes().starts_with(b"--check-startup")),
        "Usage: orbita-app --check-startup"
    );
    Ok(false)
}

fn check_startup(home: &Path, isolated: Option<&Path>) -> Result<&'static str> {
    let isolated = isolated.context("Startup check requires ORBITA_APP_HOME")?;
    let model = open_workspace(home, Some(isolated))?;
    let Some(project) = model.library.project() else {
        return Ok("PASS orbita startup project=none");
    };
    // Normal runtime open may initialize project state under HOME and .git.
    // Reading the first history page dispatches no tasks.
    orbita_app::engine::timeline::history_page(project, None)?;
    Ok("PASS orbita startup project=loaded")
}

fn main() -> Result<()> {
    let check = startup_check_requested(env::args_os().skip(1))?;
    let home = env::home_dir().context("Missing home directory")?;
    finder_path(&home)?;
    if check {
        let result = check_startup(&home, isolated_home().as_deref())
            .map_err(|_| anyhow::anyhow!("FAIL orbita startup"))?;
        println!("{result}");
        return Ok(());
    }
    desktop::run(home);
    Ok(())
}

fn library_path(home: &std::path::Path, isolated: Option<&std::path::Path>) -> PathBuf {
    isolated.map_or_else(
        || home.join("Library/Application Support/orbita"),
        PathBuf::from,
    )
}

fn isolated_home() -> Option<PathBuf> {
    env::var_os("ORBITA_APP_HOME")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
}

fn open_workspace(home: &Path, isolated: Option<&Path>) -> Result<Model> {
    let library = library_path(home, isolated);
    Model::open(library.clone()).with_context(|| format!("工作流库目录 {}", library.display()))
}

fn open_desktop_workspace(home: &Path) -> Result<Model> {
    open_workspace(home, isolated_home().as_deref())
}
