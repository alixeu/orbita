use super::*;
use std::{
    fs,
    os::unix::fs::PermissionsExt,
    time::{Duration, Instant},
};

#[test]
fn live_chat_coalesces_bursts_and_resets_on_retry() {
    let (control, stream) = stream_pair();
    let delta = json!({"usage":{},"assistantMessageEvent":{"type":"text_delta","delta":"A"}});
    for _ in 0..10_000 {
        stream.record("message_update", &delta);
    }
    let batch = control.drain().unwrap();
    assert_eq!(batch.text, "A".repeat(10_000));
    assert!(control.drain().is_none());
    stream.record("message_update", &delta);
    stream.record("auto_retry_start", &Value::Null);
    stream.record("tool_execution_start", &json!({"args":{"text":"private"}}));
    stream.record("message_update", &json!({"message":{"role":"user"},"assistantMessageEvent":{"type":"text_delta","delta":"user"}}));
    stream.record("message_update", &delta);
    let batch = control.drain().unwrap();
    assert!(batch.reset);
    assert_eq!(batch.tools_started, 1);
    assert_eq!(batch.text, "A");
    let mut preview = String::new();
    ChatBatch::append_preview(&mut preview, &"你".repeat(100_000));
    ChatBatch::append_preview(&mut preview, "好!");
    assert!(preview.ends_with("你好!") && preview.len() <= 128 * 1024);
}

#[test]
fn live_chat_batches_public_deltas_and_aborts_only_its_pi() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let repo = temp.path().canonicalize()?;
    let fake = repo.join("pi");
    fs::write(&fake, include_str!("live_fixture.py"))?;
    fs::set_permissions(&fake, fs::Permissions::from_mode(0o700))?;
    fs::write(
        repo.join(".loop.toml"),
        format!(
            "[pi]\nbinary='{}'\nmodel='fixture/test'\nprofile='{}'\n[run]\npi_idle_timeout=5\n",
            fake.display(),
            repo.join("profile").display()
        ),
    )?;
    let chat = Chat::open_in(&repo, &repo.join("home"))?;
    let (control, stream) = stream_pair();
    let (other, _unused) = stream_pair();
    std::thread::scope(|scope| -> Result<()> {
        let worker =
            scope.spawn(|| chat.turn_inner(None, None, Some("test"), None, false, Some(stream)));
        let start = Instant::now();
        let mut text = String::new();
        while start.elapsed() < Duration::from_secs(3) && !worker.is_finished() {
            if let Some(batch) = control.drain() {
                text.push_str(&batch.text);
                if text.ends_with('!') {
                    break;
                }
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        other.stop();
        assert!(!worker.is_finished(), "Pi exited before stop");
        control.stop();
        let error = worker.join().unwrap().unwrap_err();
        assert_eq!(text, "你好!");
        assert!(format!("{error:#}").contains("interrupted"), "{error:#}");
        assert!(start.elapsed() < Duration::from_secs(4));
        Ok(())
    })
}
