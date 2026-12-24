//! `lib/schedule.ts` port — 5-field cron parse/match with the exact TS field
//! semantics (steps/ranges/lists), `schedules.json` add/delete/list, the
//! `missed_times` window (#15), and the 30s tick with its 55s guard.
//!
//! Local time without a date crate: Windows converts epoch ↔ wall clock
//! through kernel32 (the same instant, DST included); elsewhere the cron
//! fields are UTC (no CI runs there today — see docs/rust-desktop-plan.md).

use crate::config::data_dir;
use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Schedule {
    pub id: String,
    pub cron: String,
    pub prompt: String,
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_run: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub missed: Option<Vec<i64>>,
    /// The folder it was created in; older schedules have none and run in
    /// the current one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<String>,
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

// ---- local time -----------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct LocalParts {
    pub year: i32,
    pub month: u32,
    pub day: u32,
    pub hour: u32,
    pub min: u32,
    /// 0 = Sunday (JS `getDay`).
    pub dow: u32,
}

/// days since epoch → (year, month, day), Howard Hinnant's algorithm.
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    (y, m as u32, d as u32)
}

/// days since epoch → (year, month, day), inverse of `civil_from_days`.
#[cfg(all(test, not(windows)))]
fn days_from_civil(y: i64, m: u64, d: u64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = if m > 2 { m - 3 } else { m + 9 };
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy as i64;
    era * 146_097 + doe - 719_468
}

fn utc_parts(ms: i64) -> LocalParts {
    let days = ms.div_euclid(86_400_000);
    let sod = ms.rem_euclid(86_400_000);
    let (year, month, day) = civil_from_days(days);
    LocalParts {
        year: year as i32,
        month,
        day,
        hour: (sod / 3_600_000) as u32,
        min: (sod / 60_000 % 60) as u32,
        dow: (days + 4).rem_euclid(7) as u32, // 1970-01-01 was a Thursday
    }
}

#[cfg(windows)]
mod sys {
    #[repr(C)]
    #[derive(Default, Clone, Copy)]
    pub struct FileTime {
        pub low: u32,
        pub high: u32,
    }

    #[repr(C)]
    #[derive(Default, Clone, Copy)]
    pub struct SystemTime {
        pub year: u16,
        pub month: u16,
        pub day_of_week: u16,
        pub day: u16,
        pub hour: u16,
        pub minute: u16,
        pub second: u16,
        pub milliseconds: u16,
    }

    #[link(name = "kernel32")]
    extern "system" {
        pub fn SystemTimeToFileTime(st: *const SystemTime, ft: *mut FileTime) -> i32;
        pub fn FileTimeToSystemTime(ft: *const FileTime, st: *mut SystemTime) -> i32;
        pub fn FileTimeToLocalFileTime(in_ft: *const FileTime, out_ft: *mut FileTime) -> i32;
        #[cfg(test)]
        pub fn TzSpecificLocalTimeToSystemTime(
            tz: *const SystemTime,
            local: *const SystemTime,
            out: *mut SystemTime,
        ) -> i32;
    }
}

/// The wall clock `at_ms` shows in the machine's time zone (JS `new Date(ms)`
/// field getters).
pub(crate) fn local_parts(at_ms: i64) -> LocalParts {
    #[cfg(windows)]
    {
        use sys::{
            FileTime, FileTimeToLocalFileTime, FileTimeToSystemTime, SystemTime,
            SystemTimeToFileTime,
        };
        let utc = utc_parts(at_ms);
        let st = SystemTime {
            year: utc.year as u16,
            month: utc.month as u16,
            day: utc.day as u16,
            hour: utc.hour as u16,
            minute: utc.min as u16,
            second: (at_ms.div_euclid(1_000).rem_euclid(60)) as u16,
            milliseconds: (at_ms.rem_euclid(1_000)) as u16,
            day_of_week: utc.dow as u16,
        };
        let mut ft = FileTime::default();
        let mut local = FileTime::default();
        let mut lst = SystemTime::default();
        unsafe {
            if SystemTimeToFileTime(&st, &mut ft) == 0
                || FileTimeToLocalFileTime(&ft, &mut local) == 0
                || FileTimeToSystemTime(&local, &mut lst) == 0
            {
                return utc; // best effort: UTC beats a wrong answer
            }
        }
        LocalParts {
            year: lst.year as i32,
            month: lst.month as u32,
            day: lst.day as u32,
            hour: lst.hour as u32,
            min: lst.minute as u32,
            dow: lst.day_of_week as u32,
        }
    }
    #[cfg(not(windows))]
    {
        utc_parts(at_ms)
    }
}

/// The start of the local day `at_ms` falls in.
pub fn local_midnight(at_ms: i64) -> i64 {
    let p = local_parts(at_ms);
    at_ms - at_ms.rem_euclid(60_000) - i64::from(p.hour * 60 + p.min) * 60_000
}

/// The epoch ms of a local wall clock (tests: JS `new Date(y, m, d, h, min)`).
#[cfg(test)]
pub(crate) fn local_to_epoch(y: i32, mo: u32, d: u32, h: u32, mi: u32) -> i64 {
    #[cfg(windows)]
    {
        use sys::{FileTime, SystemTime, SystemTimeToFileTime, TzSpecificLocalTimeToSystemTime};
        let local = SystemTime {
            year: y as u16,
            month: mo as u16,
            day: d as u16,
            hour: h as u16,
            minute: mi as u16,
            ..SystemTime::default()
        };
        let mut utc = SystemTime::default();
        let mut ft = FileTime::default();
        unsafe {
            if TzSpecificLocalTimeToSystemTime(std::ptr::null(), &local, &mut utc) == 0
                || SystemTimeToFileTime(&utc, &mut ft) == 0
            {
                panic!("local time conversion failed");
            }
        }
        let ticks = (((ft.high as u64) << 32 | ft.low as u64) as i64) - 116_444_736_000_000_000;
        ticks / 10_000
    }
    #[cfg(not(windows))]
    {
        let days = days_from_civil(y as i64, mo as u64, d as u64);
        days * 86_400_000 + (h as i64 * 3_600_000) + (mi as i64 * 60_000)
    }
}

// ---- cron -----------------------------------------------------------------

/// JS `Number()` for cron parts: empty is 0, unparseable is NaN (→ error).
fn js_num(s: &str) -> f64 {
    let t = s.trim();
    if t.is_empty() {
        0.0
    } else {
        t.parse::<f64>().unwrap_or(f64::NAN)
    }
}

fn field(spec: &str, v: u32, min: u32, max: u32) -> Result<bool, String> {
    let v = v as f64;
    for part in spec.split(',') {
        let (range, step_s) = match part.split_once('/') {
            Some((a, b)) => (a, Some(b)),
            None => (part, None),
        };
        let step = step_s.map(js_num).unwrap_or(1.0);
        let (a, b0) = if range == "*" {
            (min as f64, Some(max as f64))
        } else {
            let mut it = range.split('-').map(js_num);
            let a = it.next().unwrap_or(f64::NAN);
            (a, it.next())
        };
        let b = b0.unwrap_or(if step_s.is_some() { max as f64 } else { a });
        if a.is_nan() || b.is_nan() || step.is_nan() || step < 1.0 {
            return Err(format!("Bad cron field \"{part}\""));
        }
        if v >= a && v <= b && (v - a) % step == 0.0 {
            return Ok(true);
        }
    }
    Ok(false)
}

/// 5-field cron (minute hour day-of-month month day-of-week) in local time.
/// Throws on a malformed spec, exactly like the TS `cronMatches`.
pub fn cron_matches(cron: &str, at_ms: i64) -> Result<bool, String> {
    let f: Vec<&str> = cron.split_whitespace().collect();
    if f.len() != 5 {
        return Err("Cron needs 5 fields: minute hour day-of-month month day-of-week".to_string());
    }
    let p = local_parts(at_ms);
    if !field(f[0], p.min, 0, 59)? {
        return Ok(false);
    }
    if !field(f[1], p.hour, 0, 23)? {
        return Ok(false);
    }
    if !field(f[2], p.day, 1, 31)? {
        return Ok(false);
    }
    if !field(f[3], p.month, 1, 12)? {
        return Ok(false);
    }
    if !field(f[4], p.dow, 0, 6)? {
        return Ok(false);
    }
    Ok(true)
}

/// Cron fire times in (from, to] that fell while the app was closed (#15).
/// Shortcut: gaps longer than 30 days report only the last 30 days.
pub fn missed_times(cron: &str, from: i64, to: i64) -> Vec<i64> {
    let start = from.max(to - 30 * 86_400_000);
    let mut out = Vec::new();
    // Strictly after `from`: a fire time equal to lastRun already happened.
    let mut t = start.div_euclid(60_000) * 60_000 + 60_000;
    while t <= to {
        match cron_matches(cron, t) {
            Ok(true) => out.push(t),
            Ok(false) => {}
            Err(_) => return Vec::new(),
        }
        t += 60_000;
    }
    out
}

// ---- persistence ----------------------------------------------------------

fn file() -> std::path::PathBuf {
    data_dir().join("schedules.json")
}

pub fn list_schedules() -> Vec<Schedule> {
    let text = std::fs::read_to_string(file()).unwrap_or_else(|_| "[]".to_string());
    serde_json::from_str(&text).unwrap_or_default()
}

fn write(list: &[Schedule]) -> Result<(), String> {
    std::fs::create_dir_all(data_dir()).map_err(|e| e.to_string())?;
    let text = serde_json::to_string_pretty(list).map_err(|e| e.to_string())?;
    std::fs::write(file(), text).map_err(|e| e.to_string())
}

pub fn add_schedule(cron: &str, prompt: &str, workspace: &str) -> Result<Schedule, String> {
    cron_matches(cron, now_ms())?; // validate: throws on a bad spec
    let s = Schedule {
        id: format!("sched-{:08x}", rand::random::<u32>()),
        cron: cron.to_string(),
        prompt: prompt.to_string(),
        enabled: true,
        last_run: None,
        created_at: Some(now_ms()),
        missed: None,
        workspace: Some(workspace.to_string()),
    };
    let mut list = list_schedules();
    list.push(s.clone());
    write(&list)?;
    ensure_scheduler();
    Ok(s)
}

pub fn delete_schedule(id: &str) -> Result<(), String> {
    let list: Vec<Schedule> = list_schedules()
        .into_iter()
        .filter(|s| s.id != id)
        .collect();
    write(&list)
}

/// The settings panel's enable/disable switch: one flag, everything else kept.
pub fn set_schedule_enabled(id: &str, enabled: bool) -> Result<(), String> {
    let mut list = list_schedules();
    let hit = list
        .iter_mut()
        .find(|s| s.id == id)
        .ok_or_else(|| format!("No schedule {id}"))?;
    hit.enabled = enabled;
    write(&list)
}

/// Record runs missed while the app was closed — once per launch; the next
/// successful run moves lastRun and drops them off.
pub fn record_missed() -> Result<(), String> {
    let mut list = list_schedules();
    let to = now_ms() - 60_000; // the current minute belongs to the 30s tick
    let mut changed = false;
    for s in list.iter_mut() {
        let from = match s.last_run.or(s.created_at) {
            Some(f) if s.enabled && f <= to => f,
            _ => continue,
        };
        let times = missed_times(&s.cron, from, to);
        if times != s.missed.clone().unwrap_or_default() {
            s.missed = if times.is_empty() { None } else { Some(times) };
            changed = true;
        }
    }
    if changed {
        write(&list)?;
    }
    Ok(())
}

/// One tick's decision for one schedule: enabled, past the 55s guard, and the
/// cron matches right now.
pub fn due(s: &Schedule, now: i64) -> bool {
    if !s.enabled {
        return false;
    }
    if let Some(lr) = s.last_run {
        if now - lr < 55_000 {
            return false;
        }
    }
    cron_matches(&s.cron, now).unwrap_or(false)
}

// ---- headless run ---------------------------------------------------------

/// The whole scheduled turn inside its workspace scope (#13): headless (asks
/// are denied), then one chat saved like the TS `runHeadless`.
pub async fn run_headless(s: &Schedule) {
    let mut c = match crate::config::load() {
        Ok(c) => c,
        Err(_) => return,
    };
    c.mode = crate::config::Mode::Auto;
    if let Some(ws) = s.workspace.as_deref().filter(|w| !w.is_empty()) {
        c.workspace = ws.to_string();
        if !std::path::Path::new(ws).is_dir() {
            let why = format!("Scheduled run skipped: folder not found: {ws}");
            save_run(s, &why, &c.workspace);
            return;
        }
    }
    if c.workspace.is_empty() {
        return;
    }
    let opts = crate::agent::PrepareOpts {
        headless: true,
        chat_id: None,
        skill: None,
        ask: None,
    };
    let prepared = match crate::agent::prepare(&c, &s.prompt, opts).await {
        Ok(p) => p,
        Err(_) => return, // prepareAgent throws: no chat, like the TS catch
    };
    let (provider, model_id, keys) = match crate::config::resolve_model(&c, &c.model) {
        Ok(r) => r,
        // TS: makeModel runs inside prepareAgent, so a bad provider aborts the
        // run without saving a chat.
        Err(_) => return,
    };
    let client = crate::provider::ChatClient::new(
        provider.base_url,
        keys,
        provider.local.unwrap_or(false),
        model_id,
    );
    // Headless: no one can approve (the loop also denies every Ask).
    let approval: crate::agent::ApprovalCb = std::sync::Arc::new(|_call| {
        Box::pin(async move {
            crate::policy::Decision::Denied("Scheduled run: no one to approve".to_string())
        })
    });
    let text = match crate::agent::run_turn(
        &client,
        &prepared,
        &s.prompt,
        c.effort,
        &approval,
        &mut |_| {},
    )
    .await
    {
        Ok(r) => r.text,
        Err(e) => format!("Scheduled run failed: {e}"),
    };
    save_run(s, &text, &c.workspace);
}

fn save_run(s: &Schedule, text: &str, workspace: &str) {
    let now = now_ms();
    let id = format!("{}-{now}", s.id);
    let title: String = s.prompt.chars().take(50).collect();
    let messages = vec![
        serde_json::json!({
            "id": format!("{id}-u"),
            "role": "user",
            "parts": [{ "type": "text", "text": s.prompt }]
        }),
        serde_json::json!({
            "id": format!("{id}-a"),
            "role": "assistant",
            "parts": [{ "type": "text", "text": text }]
        }),
    ];
    let _ = crate::history::save_chat(&crate::history::Chat {
        id: id.clone(),
        title: Some(format!("\u{23f0} {title}")),
        updated: Some(now),
        messages: Some(messages),
        workspace: Some(workspace.to_string()),
        ..crate::history::Chat::default()
    });
}

// ---- one run per minute ---------------------------------------------------

/// The claim file's name: the id with anything but letters, digits, `-` and
/// `_` turned into `_`, then the minute. lib/schedule.ts names it the same way.
fn claim_name(id: &str, minute: i64) -> String {
    let safe: String = id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    format!("{safe}-{minute}")
}

/// Claim the run of `id` in the minute `at_ms` falls in. The file is created
/// "fail if it exists", so of two runners only one gets it (#139). A filesystem
/// error other than "exists" still runs the schedule: a broken claims folder
/// must not stop schedules from running.
pub fn claim_run(id: &str, at_ms: i64) -> bool {
    let dir = data_dir().join("schedule-claims");
    let minute = at_ms.div_euclid(60_000);
    if std::fs::create_dir_all(&dir).is_err() {
        return true;
    }
    expire_claims(&dir, minute);
    match std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(dir.join(claim_name(id, minute)))
    {
        Ok(_) => true,
        Err(e) => e.kind() != std::io::ErrorKind::AlreadyExists,
    }
}

/// Delete claims from more than a day before `minute`.
fn expire_claims(dir: &std::path::Path, minute: i64) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let old = name
            .rsplit_once('-')
            .and_then(|(_, m)| m.parse::<i64>().ok())
            .is_some_and(|m| m < minute - 1440);
        if old {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

// ---- scheduler ------------------------------------------------------------

static RUNNING: AtomicBool = AtomicBool::new(false);

/// 30s poll + 55s guard so each minute fires once; records missed runs (#15)
/// on first launch. Idempotent per process.
pub fn ensure_scheduler() {
    if RUNNING.swap(true, Ordering::SeqCst) {
        return;
    }
    let _ = record_missed(); // #15: surface fire times missed while closed
    std::thread::spawn(|| loop {
        std::thread::sleep(Duration::from_secs(30));
        tick();
    });
}

/// One scheduler pass: mark every due schedule last-run, then run it.
pub fn tick() -> Vec<Schedule> {
    let now = now_ms();
    let mut list = list_schedules();
    let mut due_list = Vec::new();
    for s in list.iter_mut() {
        // Two runners (desktop app and web) can both see this minute due: the first claim wins.
        if due(s, now) && claim_run(&s.id, now) {
            s.last_run = Some(now);
            due_list.push(s.clone());
        }
    }
    if !due_list.is_empty() {
        let _ = write(&list);
    }
    for s in due_list.clone() {
        std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("scheduler runtime");
            rt.block_on(run_headless(&s));
        });
    }
    due_list
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::env_lock;

    /// Minute 30000000 since the epoch; both engines name its claim the same way.
    const MINUTE: i64 = 30_000_000;

    #[test]
    fn two_runners_claim_once() {
        let _g = env_lock();
        let dir = tempfile::tempdir().unwrap();
        std::env::set_var("OPENCLAUDE_DATA", dir.path());
        let at = MINUTE * 60_000 + 5_000;
        assert!(claim_run("sched-beef0001", at));
        assert!(
            !claim_run("sched-beef0001", at + 1_000),
            "the second runner skips"
        );
        assert!(
            claim_run("sched-beef0001", at + 60_000),
            "the next minute is a new run"
        );
        let claims = dir.path().join("schedule-claims");
        assert!(claims.join("sched-beef0001-30000000").exists());
        // Ids are sanitized into file names.
        assert!(claim_run("a b/c", at));
        assert!(claims.join("a_b_c-30000000").exists());
    }

    #[test]
    fn stale_claim_expires() {
        let _g = env_lock();
        let dir = tempfile::tempdir().unwrap();
        std::env::set_var("OPENCLAUDE_DATA", dir.path());
        let claims = dir.path().join("schedule-claims");
        std::fs::create_dir_all(&claims).unwrap();
        let old = claims.join(format!("sched-beef0001-{}", MINUTE - 1441));
        std::fs::write(&old, "").unwrap();
        assert!(claim_run("sched-beef0002", MINUTE * 60_000));
        assert!(!old.exists(), "a claim from over a day ago is deleted");
    }

    /// `new Date(2026, 10, 27, 9, 30)` — a Friday in local time.
    fn fri() -> i64 {
        local_to_epoch(2026, 11, 27, 9, 30)
    }

    /// selfcheck cron matrix.
    #[test]
    fn cron_matrix() {
        assert!(cron_matches("30 9 * * 1-5", fri()).unwrap(), "Fri 09:30");
        assert!(cron_matches("*/15 * * * *", fri()).unwrap());
        assert!(!cron_matches("0 9 * * *", fri()).unwrap());
        assert!(
            !cron_matches("30 9 * * 0,6", fri()).unwrap(),
            "weekend rule skips Friday"
        );
        assert!(cron_matches("* * *", fri()).is_err(), "needs 5 fields");
        // Steps, ranges and lists keep the TS field semantics.
        let noon = local_to_epoch(2026, 12, 2, 12, 0);
        assert!(cron_matches("0 12 * * *", noon).unwrap());
        assert!(cron_matches("0 12 * * 1-5", noon).unwrap(), "Wednesday");
        // Steps: minute 10 is in 0-30/10 but not in 0-30/7 (0,7,14,21,28).
        let stepy = local_to_epoch(2026, 12, 2, 12, 10);
        assert!(cron_matches("0-30/10 12 * * *", stepy).unwrap());
        assert!(!cron_matches("0-30/7 12 * * *", stepy).unwrap());
        // Lists: day-of-month 1 or 15.
        assert!(cron_matches("0 12 1,15 * *", local_to_epoch(2026, 12, 15, 12, 0)).unwrap());
        assert!(!cron_matches("0 12 1,15 * *", noon).unwrap());
        assert!(cron_matches("bad cron", noon).is_err());
        // Out-of-range values simply never match — only NaN specs throw.
        assert!(!cron_matches("60 * * * *", noon).unwrap());
    }

    /// #15: fire times missed while the app was closed (30-day cap, exclusive
    /// of lastRun).
    #[test]
    fn missed_times_cases() {
        let at = |s: &str| {
            let (date, time) = s.split_once('T').expect("ISO local time");
            let mut d = date.split('-').map(|x| x.parse::<i32>().unwrap());
            let y = d.next().unwrap();
            let mo = d.next().unwrap() as u32;
            let da = d.next().unwrap() as u32;
            let mut t = time.split(':').map(|x| x.parse::<u32>().unwrap());
            local_to_epoch(y, mo, da, t.next().unwrap(), t.next().unwrap())
        };
        // Fri→Mon: the weekend's fires are skipped.
        assert_eq!(
            missed_times(
                "30 9 * * 1-5",
                at("2026-12-04T17:00:00"),
                at("2026-12-07T10:00:00")
            ),
            vec![at("2026-12-07T09:30:00")]
        );
        assert_eq!(
            missed_times(
                "0 12 * * *",
                at("2026-12-01T13:00:00"),
                at("2026-12-03T11:00:00")
            ),
            vec![at("2026-12-02T12:00:00")]
        );
        // The lastRun fire time itself is not missed (exclusive of from).
        assert_eq!(
            missed_times(
                "30 9 * * *",
                at("2026-12-01T09:30:00"),
                at("2026-12-03T10:00:00")
            ),
            vec![at("2026-12-02T09:30:00"), at("2026-12-03T09:30:00")]
        );
        assert_eq!(missed_times("bad cron", 0, 60_000), Vec::<i64>::new());
        assert_eq!(
            missed_times(
                "* * * * *",
                at("2026-01-01T00:00:00"),
                at("2026-02-10T00:00:00")
            )
            .len(),
            43_200,
            "30-day cap"
        );
    }

    /// The tick's 55s guard and enable flag.
    #[test]
    fn tick_guard() {
        let s = Schedule {
            id: "s".into(),
            cron: "* * * * *".into(),
            prompt: "p".into(),
            enabled: true,
            last_run: None,
            created_at: Some(0),
            missed: None,
            workspace: None,
        };
        let now = 1_000_000_000_000i64;
        assert!(due(&s, now));
        let fired = Schedule {
            last_run: Some(now - 30_000),
            ..s.clone()
        };
        assert!(!due(&fired, now), "55s guard: one fire per minute");
        let older = Schedule {
            last_run: Some(now - 60_000),
            ..s.clone()
        };
        assert!(due(&older, now));
        let off = Schedule {
            enabled: false,
            ..s.clone()
        };
        assert!(!due(&off, now));
        let bad = Schedule {
            cron: "nope".into(),
            ..s.clone()
        };
        assert!(!due(&bad, now), "a bad cron never fires");
    }

    /// add / list / delete roundtrip through schedules.json.
    #[test]
    fn schedules_roundtrip() {
        let _g = env_lock();
        let dir = tempfile::tempdir().expect("tempdir");
        std::env::set_var("OPENCLAUDE_DATA", dir.path());
        let s = add_schedule("* * * * *", "say hi", "/tmp/x").expect("add");
        assert!(s.id.starts_with("sched-"));
        assert!(s.enabled);
        assert!(
            add_schedule("bad cron", "x", "").is_err(),
            "a bad spec never stores"
        );
        let list = list_schedules();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].prompt, "say hi");
        // The file is plain JSON with the TS field names.
        let raw = std::fs::read_to_string(dir.path().join("schedules.json")).unwrap();
        assert!(
            raw.contains("\"cron\"") && raw.contains("\"enabled\""),
            "{raw}"
        );
        delete_schedule(&s.id).unwrap();
        assert!(list_schedules().is_empty());
    }

    /// The panel's toggle keeps every other field.
    #[test]
    fn toggle_keeps_the_rest() {
        let _g = env_lock();
        let dir = tempfile::tempdir().expect("tempdir");
        std::env::set_var("OPENCLAUDE_DATA", dir.path());
        let s = add_schedule("* * * * *", "say hi", "/tmp/x").expect("add");
        set_schedule_enabled(&s.id, false).expect("disable");
        let list = list_schedules();
        assert!(!list[0].enabled);
        assert_eq!(list[0].cron, "* * * * *");
        assert_eq!(list[0].prompt, "say hi");
        set_schedule_enabled("nope", true).expect_err("unknown id");
    }

    /// A schedule runs in the folder it was made for, not in whichever is
    /// open when it fires; without that folder it runs nowhere.
    #[tokio::test]
    #[allow(clippy::await_holding_lock)] // the lock guards OPENCLAUDE_DATA for the whole test
    async fn scheduled_run_uses_its_folder() {
        use crate::test_support::{spawn_mock, text_turn, tool_turn, Record};
        let _g = env_lock();
        let data = tempfile::tempdir().unwrap();
        std::env::set_var("OPENCLAUDE_DATA", data.path());
        let (own, open) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        std::fs::write(own.path().join("mine.txt"), "").unwrap();
        let mock = spawn_mock(std::sync::Arc::new(|r: &Record| {
            let body = if r.body.contains("tool_call_id") {
                text_turn("done")
            } else {
                tool_turn(&[("l", "list_files", serde_json::json!({}))])
            };
            (200, "text/event-stream".into(), body)
        }));
        let own_path = own.path().to_string_lossy().into_owned();
        crate::config::save(&crate::config::Config {
            custom: vec![serde_json::from_value(serde_json::json!({
                "id": "mock", "name": "Mock", "baseURL": mock.base_url,
                "keyName": "Mock", "example": "mock/x", "local": true
            }))
            .unwrap()],
            model: "mock/x".into(),
            memory: Some(false),
            workspace: open.path().to_string_lossy().into_owned(),
            ..Default::default()
        })
        .unwrap();
        let s = add_schedule("0 9 * * *", "list", &own_path).unwrap();
        assert_eq!(list_schedules()[0].workspace, Some(own_path.clone()));

        run_headless(&s).await;
        let last = mock.requests.lock().unwrap().last().unwrap().body.clone();
        assert!(last.contains("mine.txt"), "{last}");
        assert_eq!(
            crate::history::list_chats()[0].workspace,
            Some(own_path.clone())
        );

        let asked = mock.requests.lock().unwrap().len();
        drop(own);
        run_headless(&s).await;
        assert_eq!(mock.requests.lock().unwrap().len(), asked);
        let skipped = format!("Scheduled run skipped: folder not found: {own_path}");
        assert!(crate::history::list_chats()
            .iter()
            .filter_map(|c| c.messages.as_ref())
            .any(|m| m[1]["parts"][0]["text"] == skipped.as_str()));
    }
}
