use super::*;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub const LINE: usize = 65536;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Env {
    pub dt_s: f64,
    pub frequency_hz: f64,
    pub python_path: PathBuf,
    pub python_version: String,
    pub numpy_version: String,
    pub package_version: String,
    pub module_path: PathBuf,
    pub backend: String,
    pub precision: String,
    #[serde(deserialize_with = "unique_map")]
    pub source_sha256: BTreeMap<String, String>,
}

fn unique_map<'de, D: serde::Deserializer<'de>>(
    de: D,
) -> Result<BTreeMap<String, String>, D::Error> {
    struct Unique;
    impl<'de> serde::de::Visitor<'de> for Unique {
        type Value = BTreeMap<String, String>;
        fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
            f.write_str("不重复的源码路径")
        }
        fn visit_map<A: serde::de::MapAccess<'de>>(
            self,
            mut a: A,
        ) -> Result<Self::Value, A::Error> {
            let mut m = BTreeMap::new();
            while let Some((k, v)) = a.next_entry()? {
                if m.insert(k, v).is_some() {
                    return Err(serde::de::Error::custom("重复的源码路径"));
                }
            }
            Ok(m)
        }
    }
    de.deserialize_map(Unique)
}

// Keep the envelope and the event payload strongly typed. Flattening a JSON
// Value first would lose duplicate fields, including duplicates in a fault.
#[derive(Debug, Deserialize)]
struct Envelope {
    protocol: u32,
    run_id: String,
    seq: u32,
    #[serde(flatten)]
    event: Message,
}
#[derive(Debug, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case", deny_unknown_fields)]
enum Message {
    Checked(Env),
    Started { pid: u32 },
    Progress { steps_done: u32 },
    Finished { steps_done: u32, manifest: String },
    Cancelled { steps_done: u32 },
    Failed { fault: Fault },
}

#[derive(Debug)]
pub enum End {
    Checked(Env),
    Finished,
    Cancelled,
    Failed(Fault),
}
pub struct Stream<'a> {
    id: &'a str,
    size: Option<u32>,
    pid: u32,
    seq: u32,
    pub started: bool,
    pub steps: Option<u32>,
    pub end: Option<End>,
}
impl<'a> Stream<'a> {
    pub fn new(id: &'a str, size: Option<u32>, pid: u32) -> Self {
        Self {
            id,
            size,
            pid,
            seq: 0,
            started: false,
            steps: None,
            end: None,
        }
    }
    pub fn push(&mut self, bytes: &[u8]) -> Result<(), Fault> {
        if bytes.len() > LINE || self.end.is_some() {
            return Err(fault("PROTOCOL", "事件超长或终态后仍有事件"));
        }
        let evt: Envelope = serde_json::from_slice(bytes)
            .map_err(|e| fault("PROTOCOL", format!("事件格式错误，{e}")))?;
        if evt.protocol != 1 || evt.run_id != self.id || evt.seq != self.seq + 1 {
            return Err(fault("PROTOCOL", "协议版本、任务号或事件序号不匹配"));
        }
        self.seq = evt.seq;
        match evt.event {
            Message::Checked(e) if self.size.is_none() => self.end = Some(End::Checked(e)),
            Message::Started { pid }
                if self.size.is_some() && !self.started && pid == self.pid && pid > 0 =>
            {
                self.started = true
            }
            Message::Progress { steps_done }
                if self.started
                    && steps_done > self.steps.unwrap_or(0)
                    && Some(steps_done) <= self.size =>
            {
                self.steps = Some(steps_done)
            }
            Message::Finished {
                steps_done,
                manifest,
            } if self.started
                && manifest == "result.json"
                && Some(steps_done) == self.size
                && self.steps == self.size =>
            {
                self.end = Some(End::Finished)
            }
            Message::Cancelled { steps_done }
                if self.started && steps_done == self.steps.unwrap_or(0) =>
            {
                self.steps = Some(steps_done);
                self.end = Some(End::Cancelled)
            }
            Message::Failed { fault } => self.end = Some(End::Failed(fault)),
            _ => return Err(fault("PROTOCOL", "进程号、事件顺序、步数或清单名称异常")),
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn fixture_streams() {
        let mut s = Stream::new("fixture-cancel", Some(96), 4321);
        for l in include_str!("../../../contracts/v1/fixtures/cancel.jsonl").lines() {
            s.push(l.as_bytes()).unwrap()
        }
        assert_eq!(s.steps, Some(32));
        assert!(matches!(s.end, Some(End::Cancelled)));
        assert!(s.push(b"{}").is_err());
        let mut s = Stream::new("fixture-bad", Some(96), 4321);
        assert!(include_str!("../../../contracts/v1/fixtures/corrupt.jsonl")
            .lines()
            .try_for_each(|l| s.push(l.as_bytes()))
            .is_err());
    }
    #[test]
    fn strict_events() {
        let valid = r#"{"protocol":1,"seq":1,"run_id":"r","event":"started","pid":1}"#;
        for bad in [
            valid.replace("1", "2"),
            valid.replace("\"r\"", "\"x\""),
            valid.replace("\"pid\":1", "\"pid\":1,\"pid\":1"),
            valid.replace("\"seq\":1", "\"seq\":1,\"seq\":1"),
            valid.replace("\"pid\":1", "\"pid\":1,\"other\":0"),
            valid.replace("\"pid\":1", "\"pid\":1e2"),
            valid.replace("\"pid\":1", "\"pid\":NaN"),
            " ".repeat(LINE + 1),
        ] {
            assert!(
                Stream::new("r", Some(32), 1).push(bad.as_bytes()).is_err(),
                "{bad}"
            );
        }
        let mut s = Stream::new("r", Some(32), 1);
        s.push(valid.as_bytes()).unwrap();
        assert!(s.push(br#"{"protocol":1,"seq":2,"run_id":"r","event":"finished","steps_done":32,"manifest":"result.json"}"#).is_err());
    }
}
