//! Admission checks run before a worker claims work. Waiting never consumes a run or a retry.
use std::{
    collections::BTreeMap,
    fs::{File, TryLockError},
    path::Path,
};

use anyhow::Result;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{
    Runtime,
    settings::Settings,
    state,
    store::{self, Db},
};

pub(crate) const KEYS: [&str; 5] = [
    "host_work_limit",
    "max_load_percent",
    "min_memory_mb",
    "min_disk_mb",
    "pending_review_limit",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub(crate) struct Limits {
    pub host_work_limit: i64,
    pub max_load_percent: i64,
    pub min_memory_mb: i64,
    pub min_disk_mb: i64,
    pub pending_review_limit: i64,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            host_work_limit: 6,
            max_load_percent: 0,
            min_memory_mb: 0,
            min_disk_mb: 0,
            pending_review_limit: 0,
        }
    }
}

impl Limits {
    pub fn parse(mut read: impl FnMut(&str, i64, i64, i64) -> Result<i64>) -> Result<Self> {
        Ok(Self {
            host_work_limit: read(KEYS[0], Self::default().host_work_limit, 0, 64)?,
            max_load_percent: read(KEYS[1], 0, 0, 10000)?,
            min_memory_mb: read(KEYS[2], 0, 0, i64::MAX)?,
            min_disk_mb: read(KEYS[3], 0, 0, i64::MAX)?,
            pending_review_limit: read(KEYS[4], 0, 0, i64::MAX)?,
        })
    }
    pub fn values(self) -> [(&'static str, i64); 5] {
        [
            (KEYS[0], self.host_work_limit),
            (KEYS[1], self.max_load_percent),
            (KEYS[2], self.min_memory_mb),
            (KEYS[3], self.min_disk_mb),
            (KEYS[4], self.pending_review_limit),
        ]
    }
}

#[derive(Default, Serialize)]
struct Sample {
    load_percent: Option<i64>,
    memory_mb: Option<i64>,
    disk_mb: Option<i64>,
}

#[cfg(target_os = "macos")]
fn available_memory() -> Option<i64> {
    use std::sync::OnceLock;
    // Keep one process-wide send right, not one Mach port per scheduler tick.
    static HOST: OnceLock<libc::mach_port_t> = OnceLock::new();
    #[allow(deprecated)] // libc exposes the native Mach API used by host_statistics64.
    let host = *HOST.get_or_init(|| unsafe { libc::mach_host_self() });
    // SAFETY: vm_statistics64 contains integer counters. Older kernels fill only a prefix.
    let mut stats: libc::vm_statistics64 = unsafe { std::mem::zeroed() };
    let mut count = libc::HOST_VM_INFO64_COUNT;
    // SAFETY: HOST_VM_INFO64 writes at most `count` integer_t values to this buffer.
    let result = unsafe {
        libc::host_statistics64(
            host,
            libc::HOST_VM_INFO64,
            std::ptr::addr_of_mut!(stats).cast(),
            &mut count,
        )
    };
    if result != libc::KERN_SUCCESS {
        return None;
    }
    let pages = available_pages(&stats, count)?;
    let size = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
    (size > 0).then(|| pages * size / (1 << 20))
}

#[cfg(target_os = "macos")]
fn available_pages(
    stats: &libc::vm_statistics64,
    count: libc::mach_msg_type_number_t,
) -> Option<i64> {
    // Mach reports integer_t units. Only the prefix through inactive_count is needed.
    const REQUIRED_BYTES: usize =
        std::mem::offset_of!(libc::vm_statistics64, inactive_count) + size_of::<libc::natural_t>();
    (count as usize >= REQUIRED_BYTES.div_ceil(size_of::<libc::integer_t>()))
        .then(|| i64::from(stats.free_count) + i64::from(stats.inactive_count))
}

#[cfg(not(target_os = "macos"))]
fn available_memory() -> Option<i64> {
    let stats = std::fs::read_to_string("/proc/meminfo").ok()?;
    let line = stats
        .lines()
        .find(|line| line.starts_with("MemAvailable:"))?;
    Some(line.split_whitespace().nth(1)?.parse::<i64>().ok()? / 1024)
}

impl Sample {
    fn read(path: &Path, limits: Limits) -> Self {
        let mut sample = Self::default();
        if limits.max_load_percent > 0 {
            let mut load = 0.0;
            // SAFETY: exactly one writable double is supplied.
            if unsafe { libc::getloadavg(&mut load, 1) } == 1
                && let Ok(cores) = std::thread::available_parallelism()
            {
                sample.load_percent = Some((load * 100.0 / cores.get() as f64).round() as i64);
            }
        }
        if limits.min_memory_mb > 0 {
            sample.memory_mb = available_memory();
        }
        if limits.min_disk_mb > 0
            && let Ok(stats) = rustix::fs::statvfs(path)
        {
            sample.disk_mb =
                Some((stats.f_bavail.saturating_mul(stats.f_frsize) / (1 << 20)) as i64);
        }
        sample
    }

    fn pause(&self, limits: Limits) -> Option<String> {
        for (value, limit, high, label) in [
            (
                self.load_percent,
                limits.max_load_percent,
                true,
                "每核负载百分比",
            ),
            (
                self.memory_mb,
                limits.min_memory_mb,
                false,
                "估算可用内存 MiB",
            ),
            (
                self.disk_mb,
                limits.min_disk_mb,
                false,
                "工作区可用磁盘 MiB",
            ),
        ] {
            if limit == 0 {
                continue;
            }
            let Some(current) = value else {
                return Some(format!("无法读取{label}"));
            };
            let exceeded = if high {
                current >= limit
            } else {
                current < limit
            };
            if exceeded {
                return Some(format!("{label} {current}，阈值 {limit}"));
            }
        }
        None
    }
}

// The scheduler reserves a permit before dispatch. Parallel researchers reserve extra slots.
pub(crate) struct Permit {
    lease: Option<File>,
}

impl Drop for Permit {
    fn drop(&mut self) {
        // Another thread may be between fork and exec with a copy of this descriptor.
        // Release the flock now instead of waiting for the last inherited copy to close.
        if let Some(file) = &self.lease {
            let _ = file.unlock();
        }
    }
}

#[derive(Serialize, Deserialize)]
struct Request {
    project: String,
    limit: i64,
    since: i64,
    seen: i64,
}

#[derive(Default, Serialize, Deserialize)]
struct Admission {
    waiting: Vec<Request>,
    owners: BTreeMap<i64, Request>,
}

impl Admission {
    fn load(root: &Path, at: i64) -> Result<Self> {
        let Some(file) = state::optional_file(state::open_nofollow(&root.join("admission.json")))?
        else {
            return Ok(Self::default());
        };
        let mut state: Self = serde_json::from_reader(file)?;
        // A cancelled, one-shot or crashed requester must not strand a free slot.
        state
            .waiting
            .retain(|r| (0..5).contains(&at.saturating_sub(r.seen)));
        Ok(state)
    }

    fn status(path: &Path, project_limit: i64) -> Result<Value> {
        let Some(catalog) = path.parent().filter(|p| p.ends_with("projects")) else {
            return Ok(Value::Null);
        };
        let Some(home) = catalog.parent() else {
            return Ok(Value::Null);
        };
        let root = home.join("work-slots");
        let mut active_limit = project_limit;
        let mut occupied = Vec::new();
        let mut waiting = Vec::new();
        if let Some(gate) = state::optional_file(File::open(&root))? {
            gate.lock_shared()?;
            let at = crate::now();
            let state = Self::load(&root, at)?;
            for r in state.waiting {
                active_limit = active_limit.max(r.limit);
                waiting.push(json!({"project":r.project,"limit":r.limit,"wait_seconds":at.saturating_sub(r.since).max(0)}));
            }
            for (index, owner) in state.owners {
                let lock = root.join(index.to_string()).join("runtime.lock");
                let Some(file) = state::optional_file(state::open_nofollow(&lock))? else {
                    continue;
                };
                match file.try_lock() {
                    Ok(()) => continue,
                    Err(TryLockError::WouldBlock) => (),
                    Err(error) => return Err(error.into()),
                }
                active_limit = active_limit.max(owner.limit);
                occupied.push(json!({"slot":index+1,"project":owner.project,"limit":owner.limit}));
            }
        }
        Ok(
            json!({"source":"run.host_work_limit","project_limit":project_limit,
            "active_limit":active_limit,"occupied":occupied,"waiting":waiting}),
        )
    }
}

impl Runtime {
    pub(crate) fn work_permit(&self) -> Result<Option<Permit>> {
        if self.stopped() {
            return Ok(None);
        }
        let limits = self.settings.scheduling;
        if Sample::read(&self.store.directory, limits)
            .pause(limits)
            .is_some()
        {
            return Ok(None);
        }
        if limits.host_work_limit == 0 {
            return Ok(Some(Permit { lease: None }));
        }
        // Serialize only admission. The original per-slot flock remains authoritative,
        // including across upgrades and when a process dies before recording its release.
        let root = self.state_home.join("work-slots");
        store::private_directory(&root)?;
        let gate = File::open(&root)?;
        gate.lock()?;
        if self.stopped() {
            return Ok(None);
        }
        let at = crate::now();
        let mut state = Admission::load(&root, at)?;
        let limit = limits.host_work_limit;
        let position = state
            .waiting
            .iter()
            .position(|r| r.project == self.project_id)
            .unwrap_or(state.waiting.len());
        let mut earlier: Vec<_> = state.waiting[..position].iter().map(|r| r.limit).collect();
        let request = Request {
            project: self.project_id.clone(),
            limit,
            since: at,
            seen: at,
        };
        let mut permit = None;
        for index in 0..limit {
            let directory = root.join(index.to_string());
            store::private_directory(&directory)?;
            if let Some(lease) = state::try_runtime_lock(&directory)? {
                // Reserve at most one eligible vacancy per earlier project.
                if let Some(i) = earlier.iter().position(|&slots| slots > index) {
                    earlier.remove(i);
                    continue;
                }
                permit = Some((index, Permit { lease: Some(lease) }));
                break;
            }
        }
        let granted = if let Some((index, permit)) = permit {
            state.owners.insert(index, request);
            state.waiting.retain(|r| r.project != self.project_id);
            Some(permit)
        } else {
            if let Some(waiter) = state.waiting.get_mut(position) {
                if waiter.seen == at && waiter.limit == limit {
                    return Ok(None);
                }
                waiter.seen = at;
                waiter.limit = limit;
            } else {
                state.waiting.push(request);
            }
            None
        };
        let mut file = tempfile::NamedTempFile::new_in(&root)?;
        serde_json::to_writer(&mut file, &state)?;
        file.persist(root.join("admission.json"))?;
        Ok(granted)
    }
}

impl Db<'_> {
    pub(crate) fn defer_new(&self, settings: &Settings) -> Result<bool> {
        let limit = settings.scheduling.pending_review_limit;
        Ok(limit > 0 && self.pending_reviews()? >= limit)
    }

    pub(crate) fn scheduling_status(&self, settings: &Settings, path: &Path) -> Result<Value> {
        let limits = settings.scheduling;
        let sample = Sample::read(path, limits);
        let pending = self.pending_reviews()?;
        let defer = limits.pending_review_limit > 0 && pending >= limits.pending_review_limit;
        let reason = sample.pause(limits);
        let mut description = format!("待审 {pending} 项");
        if limits.pending_review_limit > 0 {
            description.push_str(&format!("，上限 {}", limits.pending_review_limit));
        }
        if defer {
            description.push_str("。暂缓新任务和巡检，已开始的任务继续");
        }
        if let Some(reason) = &reason {
            description.push_str(&format!("。暂停启动计算步骤，{reason}"));
        }
        let shared = Admission::status(path, limits.host_work_limit).unwrap_or(Value::Null);
        if limits.host_work_limit > 0 {
            description.push_str(&format!(
                "。本项目使用前 {} 个共享槽位",
                limits.host_work_limit
            ));
        } else {
            description.push_str("。本项目不参与共享槽位计数");
        }
        if let Some(active) = shared["active_limit"].as_i64().filter(|&n| n > 0) {
            description.push_str(&format!(
                "，本项目与当前占用、等待项目合计最多 {active} 个槽位，已占用 {} 个",
                shared["occupied"].as_array().map_or(0, Vec::len)
            ));
        }
        Ok(
            json!({"limits":limits,"observed":sample,"host_pause":reason,"pending_reviews":pending,"defer_new":defer,"summary":description,"shared_slots":shared}),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::spec_from_text;

    #[cfg(target_os = "macos")]
    #[test]
    fn memory_sample_requires_only_through_inactive_count() {
        // SAFETY: all fields are integer counters.
        let mut stats: libc::vm_statistics64 = unsafe { std::mem::zeroed() };
        stats.free_count = 7;
        stats.inactive_count = 11;
        assert_eq!(
            available_pages(&stats, libc::HOST_VM_INFO64_COUNT),
            Some(18)
        );
        assert_eq!(available_pages(&stats, 38), Some(18));
        assert_eq!(available_pages(&stats, 3), Some(18));
        assert_eq!(available_pages(&stats, 2), None);
    }

    fn project(root: &Path, name: &str) -> Result<Runtime> {
        let repo = root.join(name);
        std::fs::create_dir(&repo)?;
        crate::test_support::init_repo(&repo)?;
        std::fs::write(repo.join(".loop.toml"), "[pi]\n")?;
        Runtime::open_in(&repo, root.join("state"))
    }

    #[test]
    fn waiting_project_gets_next_shared_slot() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path().canonicalize()?;
        let mut busy = project(&root, "busy")?;
        let mut waiting = project(&root, "waiting")?;
        busy.settings.scheduling.host_work_limit = 1;
        waiting.settings.scheduling.host_work_limit = 1;
        let permit = busy.work_permit()?.unwrap();
        assert!(waiting.work_permit()?.is_none());
        drop(permit);
        assert!(busy.work_permit()?.is_none());
        let next = waiting.work_permit()?.expect("waiter gets a turn");
        drop(next);
        assert!(busy.work_permit()?.is_some());
        Ok(())
    }

    #[test]
    fn abandoned_reservations_expire_without_touching_live_leases() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path().canonicalize()?;
        let mut busy = project(&root, "busy")?;
        busy.settings.scheduling.host_work_limit = 1;
        let permit = busy.work_permit()?.unwrap();
        let slots = busy.state_home.join("work-slots");
        let path = slots.join("admission.json");
        let mut state = Admission::load(&slots, crate::now())?;
        state.waiting.push(Request {
            project: "gone".into(),
            limit: 1,
            since: 1,
            seen: 1,
        });
        std::fs::write(&path, serde_json::to_vec(&state)?)?;
        assert!(busy.work_permit()?.is_none());
        drop(permit);
        assert!(busy.work_permit()?.is_some());
        Ok(())
    }

    fn status(rt: &Runtime) -> Result<Value> {
        rt.store
            .read(|db| db.scheduling_status(&rt.settings, &rt.store.directory))
    }

    #[test]
    fn mixed_limits_report_shared_slots_and_owners() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path().canonicalize()?;
        let mut small = project(&root, "small")?;
        let large = project(&root, "large")?;
        small.settings.scheduling.host_work_limit = 1;
        let first = small.work_permit()?.unwrap();
        let second = large.work_permit()?.unwrap();
        let shared = &status(&small)?["shared_slots"];
        assert_eq!(shared["project_limit"], 1);
        assert_eq!(shared["active_limit"], 6);
        assert_eq!(shared["occupied"][0]["project"], small.project_id);
        assert_eq!(shared["occupied"][1]["project"], large.project_id);
        drop((first, second));
        assert_eq!(status(&small)?["shared_slots"]["occupied"], json!([]));
        Ok(())
    }

    #[test]
    fn projects_share_six_slots_by_default() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path().canonicalize()?;
        let first = project(&root, "first")?;
        let second = project(&root, "second")?;
        let mut permits = Vec::new();
        for project in [&first, &second].into_iter().cycle().take(6) {
            permits.push(project.work_permit()?.expect("six shared slots"));
        }
        assert!(first.work_permit()?.is_none());
        let task = second.store.write(|db| db.add_description("seventh job"))?;
        assert!(!second.tick()?);
        assert_eq!(second.store.get(&task.id)?, task);
        let released = permits.pop().unwrap();
        let _inherited = released.lease.as_ref().unwrap().try_clone()?;
        drop(released);
        let _next = first.work_permit()?.expect("reuse the freed slot");
        assert!(second.work_permit()?.is_none());
        Ok(())
    }

    #[test]
    fn busy_host_leaves_the_run_and_queue_untouched() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path().canonicalize()?;
        crate::test_support::init_repo(&root)?;
        let config = "[project]\nallowed_paths=['src/**']\n[checks.unit]\nargv=['true']\n";
        std::fs::write(root.join(".loop.toml"), config)?;
        let rt = Runtime::for_test(&root)?;
        let task = rt.store.write(|db| db.add_description("pending work"))?;
        std::fs::write(
            root.join(".loop.toml"),
            format!(
                "{config}[run]\nhost_work_limit=1\nmin_disk_mb=1000000000\nmax_load_percent=10000\nmin_memory_mb=1\npending_review_limit=2\n"
            ),
        )?;
        let mut busy = Runtime::for_test(&root)?;
        assert_eq!(rt.settings.policy, busy.settings.policy);
        assert!(!busy.tick()?);
        assert_eq!(busy.store.get(&task.id)?, task);
        assert_eq!(
            busy.store
                .read(|db| Ok(db.scalar::<i64>("SELECT COUNT(*) FROM runs", [])?))?,
            0
        );
        assert!(
            status(&busy)?["host_pause"]
                .as_str()
                .unwrap()
                .contains("磁盘")
        );
        busy.settings.scheduling.min_disk_mb = 0;
        let permit = busy.work_permit()?.unwrap();
        assert!(busy.work_permit()?.is_none());
        drop(permit);
        assert!(busy.work_permit()?.is_some());
        Ok(())
    }

    #[test]
    fn review_backlog_skips_new_work_and_allows_inflight_tasks_and_exports() -> Result<()> {
        let (_dir, store) = crate::test_support::store()?;
        store.write(|db| {
            let pending = db.add_description("wait for operator")?;
            let waiting = db.test_transition(
                &pending,
                "blocked",
                "ask",
                json!({"block":{"reason":"decision"}}),
                json!({}),
            )?;
            let new = db.add_description("new task")?;
            let active = db.add_description("already being checked")?;
            let active = db.test_transition(&active, "check", "candidate", json!({}), json!({}))?;
            let topic = db.add_fixture(
                &spec_from_text("research")?,
                json!({}),
                store::TaskMode::Brainstorming,
            )?;
            let topic = db.test_transition(
                &topic,
                "brainstorm_export",
                "approved",
                topic.data.clone(),
                json!({}),
            )?;
            assert_eq!(db.pending_reviews()?, 1);
            assert_eq!(
                db.next_ready(None, false, false, false)?.unwrap().id,
                new.id
            );
            assert_eq!(
                db.next_ready(Some(store::TaskMode::Development), false, true, false)?
                    .unwrap()
                    .id,
                active.id
            );
            assert_eq!(
                db.next_ready(Some(store::TaskMode::Brainstorming), false, true, false)?
                    .unwrap()
                    .id,
                topic.id
            );
            assert_eq!(
                db.next_ready(None, false, true, true)?.unwrap().id,
                topic.id
            );
            db.test_transition(&waiting, "done", "answered", json!({}), json!({}))?;
            assert_eq!(db.pending_reviews()?, 0);
            let deferred = db.test_transition(
                &topic,
                "done",
                "draft",
                crate::patch(
                    &topic.data,
                    json!({"brainstorm_prompt":{"kind":"final","id":"card","version":1}}),
                ),
                json!({}),
            )?;
            assert_eq!(db.pending_reviews()?, 1);
            db.patch_task(
                &deferred,
                "done",
                "defer",
                json!({"brainstorm_decisions":[{"action":"defer","request_id":"card"}]}),
                json!({}),
            )?;
            assert_eq!(db.pending_reviews()?, 0);
            assert_eq!(db.next()?.unwrap().id, new.id);
            Ok(())
        })
    }

    #[test]
    fn default_queue_keeps_brainstorming_tasks_visible_with_development_tasks() -> Result<()> {
        let (_dir, store) = crate::test_support::store()?;
        store.write(|db| {
            let development = db.add_description("已等待人工决定的研发任务")?;
            db.test_transition(
                &development,
                "blocked",
                "waiting",
                json!({"block":{"reason":"decision"}}),
                json!({}),
            )?;
            let brainstorming = db.add_fixture(
                &spec_from_text("混合队列中的思维风暴")?,
                json!({}),
                store::TaskMode::Brainstorming,
            )?;
            assert_eq!(
                db.next_ready(None, false, false, false)?.unwrap().id,
                brainstorming.id
            );
            Ok(())
        })
    }
}
