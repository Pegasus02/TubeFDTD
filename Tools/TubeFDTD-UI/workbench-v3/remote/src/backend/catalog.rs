//! Read the v1 catalog as bounded, individually authenticated RPC responses.
use super::*;
use std::collections::BTreeSet;

pub(super) const LIMIT: &str =
    "LIST_LIMIT:任务列表超出读取限制。请按任务 UUID 查询，或升级后端后分批读取";
const PAGE_SIZE: u64 = 512;
const MAX_PAGES: usize = 64;

fn cursor(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 3072
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_.~%-".contains(&b))
}

impl Session<'_> {
    /// With empty args the desktop gets either the entire checked list or an
    /// error. Diagnostics can request a single page for very large accounts.
    pub(super) fn catalog(&self, mut args: Value) -> Res<Value> {
        let all = exact(&args, &[]);
        if all {
            args = json!({"page_size":PAGE_SIZE});
        }
        guard(
            exact(&args, &["page_size"])
                || (exact(&args, &["page_size", "after"])
                    && args["after"].as_str().is_some_and(cursor)),
            INVALID,
        )?;
        let size = args["page_size"].as_u64().ok_or(INVALID)?;
        guard((1..=PAGE_SIZE).contains(&size), INVALID)?;
        let (mut tasks, mut damaged) = (Vec::new(), Vec::new());
        for _ in 0..MAX_PAGES {
            let after = args["after"].as_str().unwrap_or("");
            let mut page = self.rpc("list", args.clone())?;
            let mut keys = BTreeSet::new();
            for task in page["tasks"].as_array().ok_or(PROTOCOL)? {
                self.task(task, None)?;
                let id = string(&task["task_id"])?;
                guard(id > after && keys.insert(id), PROTOCOL)?;
            }
            if page.get("next").is_none() {
                // An older backend ignores pagination arguments and returns
                // the entire catalog. Never accept that as a continuation.
                guard(all && after.is_empty(), PROTOCOL)?;
                return Ok(page);
            }
            for error in page["damaged"].as_array().ok_or(PROTOCOL)? {
                let key = error.as_str().ok_or(PROTOCOL)?;
                guard(cursor(key) && key > after && keys.insert(key), PROTOCOL)?;
            }
            guard(keys.len() <= size as usize, PROTOCOL)?;
            if !page["next"].is_null() {
                let next = page["next"].as_str().ok_or(PROTOCOL)?;
                guard(keys.last() == Some(&next), PROTOCOL)?;
            }
            if !all {
                return Ok(page);
            }
            tasks.append(page["tasks"].as_array_mut().ok_or(PROTOCOL)?);
            damaged.append(page["damaged"].as_array_mut().ok_or(PROTOCOL)?);
            if page["next"].is_null() {
                tasks.sort_by_key(|t| std::cmp::Reverse(t["accepted"].as_u64().unwrap_or(0)));
                page["tasks"] = Value::Array(tasks);
                page["damaged"] = Value::Array(damaged);
                return Ok(page);
            }
            args["after"] = page["next"].take();
        }
        Err(LIMIT.into())
    }
}
