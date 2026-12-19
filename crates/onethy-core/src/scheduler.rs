use crate::OnethyEngine;
use chrono::{Datelike, TimeZone, Timelike, Utc};
use onethy_protocol::v2::{CreateSessionRequestV2, PromptRequestV2};
use onethy_storage::v2_store::now_ms;
use serde_json::Value;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;

pub fn start_scheduler(engine: Arc<OnethyEngine>) {
    if engine
        .v2
        .scheduler_started
        .swap(true, Ordering::SeqCst)
    {
        return;
    }

    tokio::spawn(async move {
        tracing::info!("[scheduler] Background scheduler started (interval=5s)");
        let mut interval = tokio::time::interval(Duration::from_secs(5));
        loop {
            interval.tick().await;
            run_due_schedules(&engine).await;
        }
    });
}

async fn run_due_schedules(engine: &Arc<OnethyEngine>) {
    let now = now_ms();
    let schedules = engine.store.list_schedules().unwrap_or_default();
    for mut sch in schedules {
        if sch.status != "active" {
            continue;
        }
        let Some(due) = sch.next_due_at else {
            continue;
        };
        if due > now {
            continue;
        }

        let prompt_text = sch
            .action
            .as_ref()
            .and_then(|a| a.get("prompt"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();

        if prompt_text.is_empty() {
            sch.status = "paused".to_string();
            let _ = engine.store.put_schedule(&sch);
            continue;
        }

        let target_session = if let Some(sid) = sch.session_id.clone() {
            if engine.get_session_v2(&sid).ok().flatten().is_some() {
                sid
            } else {
                create_fallback_session(engine)
            }
        } else {
            create_fallback_session(engine)
        };

        let outcome = if !target_session.is_empty() {
            match engine.prompt_v2(
                &target_session,
                PromptRequestV2 {
                    text: prompt_text,
                    ..Default::default()
                },
            ) {
                Ok(_) => "succeeded",
                Err(_) => "failed",
            }
        } else {
            "failed"
        };

        sch.run_count += 1;
        sch.last_fired_at = Some(now);
        sch.last_outcome = Some(outcome.to_string());
        sch.time.updated = now;
        tracing::info!(
            "[scheduler] Fired schedule={} session={} outcome={} run_count={}",
            sch.id,
            target_session,
            outcome,
            sch.run_count
        );

        let kind = sch.when.get("type").and_then(Value::as_str).unwrap_or("every");
        if matches!(kind, "in" | "at") {
            sch.status = "done".to_string();
            sch.next_due_at = None;
        } else {
            sch.next_due_at = compute_next_due(&sch.when, now);
            if sch.next_due_at.is_none() {
                sch.status = "done".to_string();
            }
        }
        let _ = engine.store.put_schedule(&sch);
    }
}

fn create_fallback_session(engine: &OnethyEngine) -> String {
    let dir = std::env::current_dir()
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_else(|_| ".".to_string());
    engine
        .create_session_v2(
            &dir,
            CreateSessionRequestV2 {
                title: Some("Automation Run".to_string()),
                ..Default::default()
            },
        )
        .map(|s| s.id)
        .unwrap_or_default()
}

pub fn compute_next_due(when: &Value, base_ms: i64) -> Option<i64> {
    let kind = when.get("type").and_then(Value::as_str).unwrap_or("every");
    match kind {
        "in" => {
            let delta = duration_ms_from_value(when).unwrap_or(60_000);
            Some(base_ms + delta.max(1_000))
        }
        "at" => {
            if let Some(ms) = when.get("at").and_then(Value::as_i64) {
                return Some(ms);
            }
            if let Some(s) = when.get("at").and_then(Value::as_str) {
                if let Ok(dt) = chrono::DateTime::parse_from_rfc3339(s) {
                    return Some(dt.timestamp_millis());
                }
            }
            None
        }
        "every" => {
            let interval = duration_ms_from_value(when).unwrap_or(3_600_000);
            Some(base_ms + interval.max(5_000))
        }
        "cron" => {
            let expr = when.get("cron").or_else(|| when.get("expression")).and_then(Value::as_str)?;
            next_cron_ms(expr, base_ms)
        }
        _ => Some(base_ms + 3_600_000),
    }
}

fn duration_ms_from_value(v: &Value) -> Option<i64> {
    if let Some(ms) = v.get("ms").and_then(Value::as_i64) {
        return Some(ms);
    }
    if let Some(s) = v.get("seconds").and_then(Value::as_i64) {
        return Some(s * 1_000);
    }
    if let Some(m) = v.get("minutes").and_then(Value::as_i64) {
        return Some(m * 60_000);
    }
    if let Some(h) = v.get("hours").and_then(Value::as_i64) {
        return Some(h * 3_600_000);
    }
    None
}

fn next_cron_ms(expr: &str, base_ms: i64) -> Option<i64> {
    let fields: Vec<&str> = expr.split_whitespace().collect();
    if fields.len() != 5 {
        return None;
    }
    let start_sec = (base_ms / 1000) + 60;
    let start_aligned = start_sec - (start_sec % 60);
    for step in 0..10_080i64 {
        let candidate_sec = start_aligned + step * 60;
        let Some(dt) = Utc.timestamp_opt(candidate_sec, 0).single() else {
            continue;
        };
        if cron_match(fields[0], dt.minute())
            && cron_match(fields[1], dt.hour())
            && cron_match(fields[2], dt.day())
            && cron_match(fields[3], dt.month())
            && cron_match(fields[4], dt.weekday().num_days_from_sunday())
        {
            return Some(candidate_sec * 1000);
        }
    }
    None
}

fn cron_match(field: &str, val: u32) -> bool {
    if field == "*" {
        return true;
    }
    for part in field.split(',') {
        let part = part.trim();
        if let Some(step_str) = part.strip_prefix("*/") {
            if let Ok(step) = step_str.parse::<u32>() {
                if step > 0 && val.is_multiple_of(step) {
                    return true;
                }
            }
        } else if let Some((a, b)) = part.split_once('-') {
            if let (Ok(lo), Ok(hi)) = (a.parse::<u32>(), b.parse::<u32>()) {
                if val >= lo && val <= hi {
                    return true;
                }
            }
        } else if let Ok(exact) = part.parse::<u32>() {
            if val == exact {
                return true;
            }
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn computes_next_due_for_in_every_and_cron() {
        let now = 1_750_000_000_000;
        assert_eq!(compute_next_due(&json!({ "type": "in", "seconds": 30 }), now), Some(now + 30_000));
        assert_eq!(compute_next_due(&json!({ "type": "every", "minutes": 5 }), now), Some(now + 300_000));
        let next = compute_next_due(&json!({ "type": "cron", "cron": "*/15 * * * *" }), now).unwrap();
        assert!(next > now);
        let dt = Utc.timestamp_millis_opt(next).single().unwrap();
        assert_eq!(dt.minute() % 15, 0);
    }
}
