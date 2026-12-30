use std::{fs, io, path::Path};

use anyhow::{Context, Result, ensure};
use serde::Deserialize;

use super::IssueAppSettings;
use crate::state::{directory_id, open_nofollow, optional_file};

const FILE: &str = "github-app.toml";

pub(super) fn load(state_dir: &Path) -> Result<Option<IssueAppSettings>> {
    if let Some(home) = state_dir
        .parent()
        .filter(|catalog| catalog.ends_with("projects"))
        .and_then(Path::parent)
        && let Some(id) = directory_id(state_dir)?
    {
        // Never follow a redirect to another project's credentials, even a dangling link.
        let mut dir = home.to_owned();
        for part in ["config", &id] {
            dir.push(part);
            let Some(meta) = optional_file(fs::symlink_metadata(&dir))? else {
                return read(&state_dir.join(FILE));
            };
            ensure!(meta.is_dir(), "Expected a directory at {}", dir.display());
        }
        if let Some(app) = read(&dir.join(FILE))? {
            return Ok(Some(app));
        }
    }
    read(&state_dir.join(FILE))
}

fn read(path: &Path) -> Result<Option<IssueAppSettings>> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct LocalApp {
        github_app: IssueAppSettings,
    }
    let Some(file) =
        optional_file(open_nofollow(path)).with_context(|| format!("Open {}", path.display()))?
    else {
        return Ok(None);
    };
    ensure!(
        file.metadata()?.is_file(),
        "Expected a regular file at {}",
        path.display()
    );
    let app = toml::from_str::<LocalApp>(&io::read_to_string(file)?)
        .with_context(|| format!("Parse {}", path.display()))?
        .github_app;
    ensure!(
        app.app_id > 0 && app.bot_id > 0 && app.key_file.is_absolute(),
        "Set positive app_id and bot_id values and an absolute key_file in github-app.toml."
    );
    Ok(Some(app))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    #[test]
    fn github_app_prefers_project_id_and_never_falls_back_on_errors() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let home = temp.path().canonicalize()?;
        let state = home.join("projects/example");
        let id = "0123456789abcdef0123456789abcdef";
        let config = home.join("config").join(id);
        fs::create_dir_all(&state)?;
        fs::write(state.join("pi-loop-id"), id)?;
        let legacy = "[github_app]\napp_id=1\nbot_id=2\nkey_file='/fixture.pem'";
        fs::write(state.join(FILE), legacy)?;
        assert_eq!(load(&state)?.unwrap().app_id, 1);
        assert!(!config.exists());
        fs::create_dir_all(&config)?;
        let file = config.join(FILE);
        fs::write(&file, legacy.replace("app_id=1", "app_id=3"))?;
        assert_eq!(load(&state)?.unwrap().app_id, 3);
        fs::write(&file, "invalid")?;
        assert!(load(&state).is_err());
        fs::remove_file(&file)?;
        symlink(state.join(FILE), &file)?;
        assert!(load(&state).is_err());
        fs::remove_file(&file)?;
        fs::remove_dir(&config)?;
        symlink(&state, &config)?;
        assert!(load(&state).is_err());
        assert_eq!(fs::read_to_string(state.join(FILE))?, legacy);
        Ok(())
    }
}
