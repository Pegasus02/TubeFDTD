//! Acceptance-only GUI driver. Compiled out of ordinary builds.
//! Commands are consumed once and dispatched through the same UI controller.
use super::*;

pub(super) struct Audit {
    dir: PathBuf,
    ticket: Option<String>,
}
impl Audit {
    pub(super) fn reply(&mut self, op: &str, answer: &Result<Value>) {
        let Some(id) = self.ticket.take() else {
            return;
        };
        let mut out = json!({"id":id,"op":op,"pid":std::process::id(),"ok":answer.is_ok()});
        match answer {
            Ok(v) => out["result"] = v.clone(),
            Err(e) => out["error"] = json!(e),
        }
        // Do not overwrite any previous command or response.
        let _ = immutable(
            &self.dir.join(format!("{id}.json")),
            out.to_string().as_bytes(),
        );
    }
    fn next(&mut self) -> Result<Option<Value>> {
        let path = inside(&self.dir, "in.json")?;
        if !path.is_file() || self.ticket.is_some() {
            return Ok(None);
        }
        let cmd = parse(&read(&path, 16 * 1024)?)?;
        let id = text(&cmd["id"])?;
        check(
            !id.is_empty()
                && id.len() < 64
                && !id.eq_ignore_ascii_case("in")
                && id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'),
            "验收指令编号无效",
        )?;
        let archive = self.dir.join(format!("{id}.request.json"));
        check(
            !archive.exists() && !self.dir.join(format!("{id}.json")).exists(),
            "请使用新的验收指令编号",
        )?;
        std::fs::rename(&path, archive).map_err(io)?;
        self.ticket = Some(id.to_string());
        Ok(Some(cmd))
    }
}
impl Studio {
    pub(crate) fn setup_audit(&mut self) -> Result<()> {
        if std::env::var("TUBEFDTD_BACKEND_AUDIT").as_deref() != Ok("1") {
            return Ok(());
        }
        let test_root = std::env::var_os("TUBE_STUDIO_ROOT").map(PathBuf::from);
        let pairings = std::env::var_os("TUBEFDTD_PAIRINGS").map(PathBuf::from);
        check(
            self.backend.call.is_some()
                && test_root.as_ref() == Some(&self.link.root)
                && self.link.root.is_absolute()
                && pairings.is_some_and(|p| p.is_absolute()),
            "验收须指定独立测试目录和独立配对目录",
        )?;
        let dir = inside(&self.link.root, "audit")?;
        std::fs::create_dir_all(&dir).map_err(io)?;
        self.backend.audit = Some(Audit { dir, ticket: None });
        self.switch(Page::Backend);
        Ok(())
    }
    pub(super) fn poll_audit(&mut self) {
        if self.backend.flight.is_some() {
            return;
        }
        let Some(driver) = &mut self.backend.audit else {
            return;
        };
        let cmd = match driver.next() {
            Ok(Some(cmd)) => cmd,
            Ok(None) => return,
            Err(e) => {
                self.backend.err = e;
                return;
            }
        };
        let op = cmd["op"].as_str().unwrap_or_default();
        if op == "close" {
            driver.reply(op, &Ok(json!({"closing":true})));
            self.ask(Intent::Close);
            return;
        }
        self.page = Page::Backend;
        let profile = cmd["profile"].as_str().unwrap_or("cluster-test");
        if self.backend.profile != profile {
            self.backend.disconnect();
            self.backend.identity = Value::Null;
            self.backend.profile = profile.into();
        }
        let args = cmd.get("args").cloned().unwrap_or_else(|| json!({}));
        if let Err(e) = self.backend.start(&self.link.root, op, args) {
            self.backend.err = e.clone();
            if let Some(driver) = &mut self.backend.audit {
                driver.reply(op, &Err(e));
            }
        }
    }
}
