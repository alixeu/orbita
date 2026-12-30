//! Offline ordinary-chat recovery at increasing journal sizes.
use anyhow::{Context, Result, ensure};
use orbita::{string, workflow::chat};
use rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};
use std::{env, fs, process::Command, time::Instant};

#[test]
fn ordinary_history_scale() -> Result<()> {
    const CHILD: &str = "ORBITA_SCALE_FIXTURE";
    if env::var_os(CHILD).is_none() {
        let home = tempfile::tempdir()?;
        let status = Command::new(env::current_exe()?)
            .args(["--exact", "ordinary_history_scale", "--nocapture"])
            .env_clear()
            .env(CHILD, home.path().canonicalize()?)
            .env(
                "ORBITA_SCALE_TIMINGS",
                if env::var("ORBITA_SCALE_TIMINGS").as_deref() == Ok("1") {
                    "1"
                } else {
                    "0"
                },
            )
            .env("HOME", home.path())
            .env("PATH", "/usr/bin:/bin")
            .env("PI_OFFLINE", "1")
            .current_dir(home.path())
            .status()?;
        ensure!(
            status.success() && home.path().join("project").is_dir(),
            "{status}"
        );
        return Ok(());
    }
    let home = env::current_dir()?;
    ensure!(
        home == env::home_dir().context("fixture home")?.canonicalize()?
            && home.as_os_str() == env::var_os(CHILD).unwrap()
    );
    let repo = home.join("project");
    fs::create_dir(&repo)?;
    let open = |id: Option<&str>| chat::turn(&repo, id, None, None, None, false);
    let first = open(None)?;
    let other = open(None)?;
    let thread = string(&first, "thread_id")?;
    let unrelated = string(&other, "thread_id")?;
    assert_ne!(thread, unrelated);
    let directory = fs::read_dir(home.join(".loopllm/chats"))?
        .next()
        .context("fixture store")??
        .path();
    let path = directory.join("state.sqlite3");
    let mut prior = 0;
    for count in [100, 1_000, 10_000] {
        // Seed only the fixture journal. Reopen through the public API after closing SQLite.
        let mut db = Connection::open_with_flags(&path, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
        let tx = db.transaction()?;
        let body = "x".repeat(512);
        for i in prior..count {
            for id in [thread, unrelated] {
                let data = json!({"thread_id":id, "message_id":format!("{id}-{i}"),
                    "role":if i%2==0 {"user"} else {"assistant"}, "text":body});
                tx.execute(
                    "INSERT INTO events(kind,data,created_at) VALUES('chat_message',?1,?2)",
                    (&data, i),
                )?;
            }
        }
        tx.commit()?;
        drop(db);
        prior = count;
        let recovered = open(Some(thread))?;
        let messages = recovered["messages"].as_array().context("messages")?;
        assert_eq!(messages.len(), count);
        for (i, message) in messages.iter().enumerate() {
            assert_eq!(message["thread_id"], thread);
            assert_eq!(message["message_id"], format!("{thread}-{i}"));
            assert_eq!(message["text"], body);
        }
        if env::var("ORBITA_SCALE_TIMINGS").as_deref() != Ok("1") {
            continue;
        }
        let bytes = serde_json::to_vec(&recovered)?.len();
        drop(recovered);
        let mut samples = [0.; 7];
        for sample in &mut samples {
            let start = Instant::now();
            let result = open(Some(thread))?;
            *sample = start.elapsed().as_secs_f64() * 1000.;
            assert_eq!(
                result["messages"].as_array().map(Vec::<Value>::len),
                Some(count)
            );
        }
        samples.sort_by(f64::total_cmp);
        eprintln!(
            "chat messages={count} bytes={bytes} median_ms={:.3} max_ms={:.3}",
            samples[3], samples[6]
        );
    }
    // Keep both long threads and add 98 independent roots in this process.
    let mut ids = Vec::new();
    for _ in 0..98 {
        ids.push(string(&open(None)?, "thread_id")?.to_owned());
    }
    let timings = env::var("ORBITA_SCALE_TIMINGS").as_deref() == Ok("1");
    let mut db = Connection::open_with_flags(&path, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
    let start = Instant::now();
    let tx = db.transaction()?;
    for id in &ids {
        for i in 0..50 {
            let run = format!("{id}-{i}");
            for (kind, data) in [
                (
                    "chat_message",
                    json!({"thread_id":id,"run_id":run,"role":"user","text":format!("{id}-{i}")}),
                ),
                ("chat_work", json!({"thread_id":id,"elapsed_ms":i})),
                (
                    "chat_message",
                    json!({"thread_id":id,"run_id":run,"role":"assistant","text":"answer"}),
                ),
                (
                    "chat_run_finished",
                    json!({"thread_id":id,"status":"completed","model":"offline"}),
                ),
            ] {
                tx.execute(
                    "INSERT INTO events(kind,run_id,data,created_at) VALUES(?,?,?,?)",
                    (kind, &run, data, i),
                )?;
            }
        }
    }
    tx.commit()?;
    if timings {
        eprintln!(
            "chat seed_events=19600 elapsed_ms={:.3}",
            start.elapsed().as_secs_f64() * 1000.
        );
    }
    drop(db);
    let start = Instant::now();
    let mut samples = Vec::new();
    for id in &ids {
        let now = Instant::now();
        let result = chat::source_history(&repo, id, id)?;
        samples.push(now.elapsed().as_secs_f64() * 1000.);
        let messages = result["messages"].as_array().context("short history")?;
        assert_eq!(messages.len(), 100);
        for i in 0..50 {
            assert_eq!(messages[2 * i]["text"], format!("{id}-{i}"));
            assert_eq!(messages[2 * i + 1]["thread_id"], id.as_str());
            assert_eq!(result["work"][(2 * i + 1).to_string()]["elapsed_ms"], i);
        }
    }
    for id in [thread, unrelated] {
        let result = chat::source_history(&repo, id, id)?;
        assert_eq!(
            result["messages"].as_array().context("long history")?.len(),
            prior
        );
        assert_eq!(result["messages"][prior - 1]["thread_id"], id);
    }
    if timings {
        samples.sort_by(f64::total_cmp);
        eprintln!(
            "chat persisted=100 active=0 serial_read_and_check_ms={:.3} short_median_ms={:.3} short_max_ms={:.3}",
            start.elapsed().as_secs_f64() * 1000.,
            samples[49],
            samples[97]
        );
    }
    Ok(())
}
