//! One writer per job under the workspace lock. Publish a complete snapshot
//! like state.json and check it through a fresh handle. Do not retry requests.
use super::{guard, io, local_retry, Res, Value};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
};
const LOST: &str = "INCOMPLETE:事件日志变化或写后读回不一致，请保留任务目录";

#[derive(Default)]
pub struct Journal {
    stream: Option<(PathBuf, Vec<u8>)>,
}
impl Journal {
    pub fn open(&mut self, path: &Path) -> Res<()> {
        const INVALID: &str = "INCOMPLETE:事件日志路径变化或末行不完整，请保留原始记录";
        if let Some((current, _)) = &self.stream {
            return guard(current == path, INVALID);
        }
        let data = if path.try_exists().map_err(io)? {
            local_retry(|| fs::read(path))?
        } else {
            Vec::new()
        };
        guard(data.is_empty() || data.ends_with(b"\n"), INVALID)?;
        self.stream = Some((path.to_owned(), data));
        Ok(())
    }

    pub fn append(&mut self, path: &Path, value: &Value) -> Res<()> {
        self.open(path)?;
        let (_, data) = self.stream.as_mut().ok_or(LOST)?;
        let dir = path.parent().ok_or(LOST)?;
        let line = format!("{value}\n");
        // Avoid overwriting a concurrent replacement or an interrupted tail.
        if !data.is_empty() || path.try_exists().map_err(io)? {
            guard(local_retry(|| fs::read(path))? == *data, LOST)?;
        }
        local_retry(|| {
            let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
            tmp.write_all(data)?;
            tmp.write_all(line.as_bytes())?;
            tmp.as_file().sync_all()?;
            tmp.persist(path).map_err(|e| e.error)?;
            Ok(())
        })?;
        data.extend_from_slice(line.as_bytes());
        guard(local_retry(|| fs::read(path))? == *data, LOST)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::fs;

    #[test]
    fn external_replacement_is_preserved() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("events.jsonl");
        let mut log = Journal::default();
        log.append(&p, &json!({"seq":1})).unwrap();
        let changed = b"{\"seq\":9}\n";
        fs::write(&p, changed).unwrap();
        assert!(log.append(&p, &json!({"seq":2})).is_err());
        assert_eq!(fs::read(&p).unwrap(), changed);
    }

    #[test]
    fn interrupted_tail_is_preserved() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("events.jsonl");
        fs::write(&p, b"{\"seq\":").unwrap();
        assert!(Journal::default().append(&p, &json!({"seq":1})).is_err());
        assert_eq!(fs::read(&p).unwrap(), b"{\"seq\":");
    }

    #[test]
    fn interleaved_bursts_close_and_reopen() {
        let d = tempfile::tempdir().unwrap();
        let paths = ["activity.jsonl", "events.jsonl", "transport.jsonl"].map(|p| d.path().join(p));
        for block in 0..3 {
            let mut logs = paths.each_ref().map(|_| Journal::default());
            for i in 0..40 {
                for (j, log) in logs.iter_mut().enumerate() {
                    log.append(
                        &paths[j],
                        &json!({"seq":block*40+i+1,"stream":j,"text":"求解进度"}),
                    )
                    .unwrap();
                }
            }
            assert!(logs[0].append(&paths[1], &json!({})).is_err());
        }
        for (j, path) in paths.iter().enumerate() {
            let text = fs::read_to_string(path).unwrap();
            assert_eq!(text.lines().count(), 120);
            for (i, row) in text.lines().enumerate() {
                assert_eq!(
                    serde_json::from_str::<Value>(row).unwrap(),
                    json!({"seq":i+1,"stream":j,"text":"求解进度"})
                );
            }
        }
    }
}
