//! Run with cargo test --locked --offline -p orbita --test team_selfcheck -- --ignored --nocapture
use anyhow::{Result, ensure};
use orbita::{
    string,
    workflow::{
        chat,
        library::{Role, Shelf, Tool},
    },
};
use std::{env, fs, process::Command, time::Instant};

#[test]
#[ignore = "local benchmark with pinned Pi"]
fn selfcheck() -> Result<()> {
    let Some(count) = env::var_os("ORBITA_SELF_CHECK_COUNT") else {
        ensure!(
            Command::new("python3")
                .args(["-IB", "tests/fixtures/team-selfcheck/run.py"])
                .arg(env::current_exe()?)
                .status()?
                .success()
        );
        return Ok(());
    };
    let repo = env::current_dir()?;
    let home = env::home_dir().unwrap();
    ensure!(repo == home.join("repo"));
    let members: Vec<_> = (0..count.to_str().unwrap().parse::<usize>()?)
        .map(|i| format!("worker{i}"))
        .collect();
    let shelf = Shelf {
        roles: members
            .iter()
            .map(|id| Role {
                id: id.clone(),
                name: id.clone(),
                prompt: format!("Run only assigned shard {id}."),
                tools: vec!["runner".into()],
                ..Role::default()
            })
            .collect(),
        tools: vec![Tool {
            id: "runner".into(),
            name: "Test runner".into(),
            tool: "bash".into(),
            guidance: "Run the assigned tests.".into(),
        }],
        ..Shelf::default()
    };
    let snapshot = shelf.chat_snapshot("Tests", &members)?;
    let view = chat::set_library_team(&repo, None, &snapshot, &members)?;
    let (_, stream) = chat::stream_pair();
    let start = Instant::now();
    let result = stream.invite(
        &repo,
        string(&view, "thread_id")?,
        Some("fixture/parent"),
        "Run the test assignment.",
        &members,
        chat::InvitationContext {
            team_digest: string(&view["team"], "digest")?,
            model: view["model"].as_str(),
        },
    );
    fs::write(
        home.join("elapsed"),
        start.elapsed().as_secs_f64().to_string(),
    )?;
    let chat::ChatOutcome::Completed(history) = result? else {
        anyhow::bail!("Stopped")
    };
    fs::write(
        home.join("history.json"),
        serde_json::to_vec_pretty(&history)?,
    )?;
    Ok(())
}
