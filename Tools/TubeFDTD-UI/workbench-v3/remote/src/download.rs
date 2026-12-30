use super::*;
fn inventory(dir: &Path, files: &Value) -> Res<()> {
    for (name, entry) in files.as_object().ok_or(SHORT)? {
        let length = entry[0].as_u64().ok_or(SHORT)?;
        guard(length <= 32 * MIB, LIMIT)?;
        let data = read(&dir.join(name), length)?;
        guard(data.len() as u64 == length, SHORT)?;
        guard(sha(&data) == entry[1], HASH)?;
    }
    Ok(())
}
impl Job {
    pub(super) fn verify_probe(&self) -> Res<()> {
        let dir = folder(&self.dir, "probe")?;
        let check = strict(&read(&dir.join("verification.json"), MIB)?)?;
        guard(
            check == self.data["verification"]
                && check["probe"] == true
                && exact(&check["files"], &["exit.json", "stderr.log"]),
            HASH,
        )?;
        inventory(&dir, &check["files"])?;
        let exit = self.validate_exit(&dir, &check)?;
        guard(exit["state"] == "probed", SHORT)
    }
    fn expected(&self) -> Res<BTreeSet<String>> {
        let mut names = BTreeSet::from(["exit.json".into(), "stderr.log".into()]);
        if self.data["probe"] == false {
            names.extend(["worker.jsonl", "result.json", "e.bin", "z0h.bin"].map(String::from));
            let b = folder(&self.dir, "upload/bundle")?;
            let input = strict(&read(&b.join("input.json"), MIB)?)?;
            for m in input["physics"]["monitors"].as_array().ok_or(SHORT)? {
                let id = string(&m["id"])?;
                guard(ident(id), BAD)?;
                for field in ["e", "h"] {
                    names.insert(format!("{id}.{field}.bin"));
                }
            }
        }
        Ok(names)
    }
    fn validate_exit(&self, dir: &Path, reply: &Value) -> Res<Value> {
        let exit = strict(&read(&dir.join("exit.json"), MIB)?)?;
        let d = &self.data;
        let intent = strict(&read(&self.dir.join("upload/intent.json"), MIB)?)?;
        guard(
            reply["exit"] == "0:0"
                && reply["slurm"] == "COMPLETED"
                && exit["code"] == 0
                && exit["job_id"] == d["job_id"]
                && exit["run_id"] == d["run_id"]
                && exit["token"] == d["token"]
                && exit["probe"] == d["probe"]
                && exit["node"].as_str().is_some_and(ident)
                && exit["node"] == reply["node"]
                && exit["partition"] == intent["partition"]
                && exit["cpus"] == 1
                && exit["gpu"] == intent["gpu"]
                && exit["reserved_gpu"] == intent["reserved_gpu"]
                && exit["mem_mib"].as_u64().is_some_and(|x| x > 0 && x <= 2048)
                && exit["physical_acceptance"] == "not_performed"
                && exit["device"]["id"].is_string(),
            SHORT,
        )?;
        Ok(exit)
    }
    fn check_result(&self, dir: &Path, exit: &Value) -> Res<Value> {
        let up = folder(&self.dir, "upload")?;
        let intent = strict(&read(&up.join("intent.json"), MIB)?)?;
        let req = read(&up.join("request.json"), MIB)?;
        guard(sha(&req) == intent["files"]["request.json"], HASH)?;
        let request = strict(&req)?;
        guard(
            request["body"]["run_id"] == self.data["run_id"]
                && request["body"]["target"] == self.data["target"],
            STALE,
        )?;
        let input = verify::input(
            &folder(&up, "bundle")?,
            string(&request["body"]["input_sha256"])?,
        )?;
        guard(
            exit["launch_exit"] == 0
                && exit["preflight_exit"] == 0
                && exit["state"] == "exported"
                && exit["input_sha256"] == request["body"]["input_sha256"]
                && exit["eps_sha256"] == input["eps"]["sha256"]
                && exit["result_sha256"] == sha(&read(&dir.join("result.json"), MIB)?),
            SHORT,
        )?;
        let result = verify::result(dir, &input, &request, string(&self.data["job_id"])?)?;
        guard(
            result["allocation"]["job_partition"] == exit["partition"]
                && result["device"]["id"] == exit["device"]["id"]
                && string(&result["node"])?.split('.').next() == exit["node"].as_str(),
            STALE,
        )?;
        let adapter = strict(&read(&up.join("local/adapter.json"), MIB)?)?;
        for path in SOURCES.iter().filter(|s| s.starts_with("src/")) {
            guard(
                result["versions"]["kernel_files"][path] == adapter["files"][path],
                HASH,
            )?;
        }
        Ok(result)
    }
    fn worker_log(&self, dir: &Path, exit: &Value) -> Res<Vec<Value>> {
        let raw = read(&dir.join("worker.jsonl"), 8 * MIB)?;
        let req = strict(&read(&self.dir.join("upload/request.json"), MIB)?)?;
        let mut step = 0;
        let mut order = 0;
        let mut events = vec![];
        guard(raw.ends_with(b"\n"), SHORT)?;
        for (n, row) in raw[..raw.len() - 1].split(|x| *x == b'\n').enumerate() {
            let e = strict(row)?;
            guard(
                e["v"] == 2
                    && e["id"] == req["id"]
                    && e["run_id"] == self.data["run_id"]
                    && e["seq"] == n + 1,
                SHORT,
            )?;
            let b = &e["body"];
            match string(&e["type"])? {
                "state" => {
                    let name = string(&b["state"])?;
                    guard(
                        [
                            "checked",
                            "running",
                            "solver_exited",
                            "exporting",
                            "exported",
                        ]
                        .get(order)
                            == Some(&name),
                        SHORT,
                    )?;
                    if name == "exported" {
                        guard(b["manifest_sha256"] == exit["result_sha256"], HASH)?
                    }
                    order += 1;
                }
                "progress" => {
                    let s = b["step"].as_u64().ok_or(SHORT)?;
                    guard(
                        order == 2
                            && s > step
                            && b["total"] == self.data["total"]
                            && b["elapsed_ms"].is_u64()
                            && exact(b, &["step", "total", "elapsed_ms"]),
                        SHORT,
                    )?;
                    step = s;
                }
                _ => return Err(SHORT.into()),
            }
            events.push(e)
        }
        guard(
            order == 5 && step == self.data["total"].as_u64().ok_or(SHORT)?,
            SHORT,
        )?;
        Ok(events)
    }
    pub(super) fn verify_existing(&self) -> Res<()> {
        let dir = folder(&self.dir, "verified")?;
        let check = strict(&read(&dir.join("verification.json"), MIB)?)?;
        guard(check == self.data["verification"], HASH)?;
        let files = &check["files"];
        guard(
            files
                .as_object()
                .ok_or(SHORT)?
                .keys()
                .cloned()
                .collect::<BTreeSet<_>>()
                == self.expected()?,
            SHORT,
        )?;
        inventory(&dir, files)?;
        let exit = self.validate_exit(&dir, &check)?;
        self.check_result(&dir, &exit)?;
        self.worker_log(&dir, &exit)?;
        Ok(())
    }
    pub(super) fn existing(&self, r: &mut Response) -> Res<()> {
        self.verify_existing()?;
        r.emit("verified",json!({"manifest":format!("remote/{}/verified/result.json",string(&self.data["run_id"])?),"job_id":self.data["job_id"]}));
        Ok(())
    }
    pub(super) fn collect(
        &mut self,
        reply: &Value,
        p: &Profile,
        link: &dyn Link,
        r: &mut Response,
    ) -> Res<()> {
        let ok = reply["state"] == "exported";
        let names = self.expected()?;
        let files = reply["files"].as_object().ok_or(SHORT)?;
        let mut total = 0u64;
        let mut batch = format!("cd {}/{}\n", p.workdir, string(&self.data["run_id"])?);
        for (name, a) in files {
            guard(
                names.contains(name) && safe_path(name) && !name.contains('/'),
                BAD,
            )?;
            total = total
                .checked_add(a[0].as_u64().ok_or(SHORT)?)
                .ok_or(LIMIT)?;
            guard(total <= 32 * MIB, LIMIT)?;
            batch.push_str(&format!("get {name} {name}\n"));
        }
        if ok {
            guard(names.len() == files.len(), SHORT)?
        }
        if files.is_empty() {
            return Ok(());
        }
        let tmp = self.dir.join(format!("pull-{}.partial", token()?));
        fs::create_dir(&tmp).map_err(io)?;
        link.files(&tmp, &batch)?;
        inventory(&tmp, &reply["files"])?;
        if !ok {
            self.data["diagnostic"] = json!(tmp.file_name().ok_or(BAD)?);
            self.save()?;
            if files.contains_key("exit.json") {
                let failure = strict(&read(&tmp.join("exit.json"), MIB)?)?;
                guard(
                    failure["job_id"] == self.data["job_id"]
                        && failure["token"] == self.data["token"],
                    STALE,
                )?;
                if let Some(code) = failure["error"].as_str() {
                    return Err(reason_text(code));
                }
            }
            return Ok(());
        }
        let exit = self.validate_exit(&tmp, reply)?;
        guard(exit["mem_mib"] == p.mem_mib, SHORT)?;
        let probe = self.data["probe"] == true;
        if probe {
            guard(exit["state"] == "probed", SHORT)?;
        } else {
            self.check_result(&tmp, &exit)?;
            let events = self.worker_log(&tmp, &exit)?;
            for event in events {
                if event["type"] == "progress" {
                    self.progress(&event["body"], r)?
                } else if let Some(s @ ("running" | "solver_exited" | "exporting" | "exported")) =
                    event["body"]["state"].as_str()
                {
                    self.event("state", json!({"state":s,"job_id":self.data["job_id"]}), r)?;
                }
            }
        }
        let mut check = reply.clone();
        check["physical_acceptance"] = json!("not_performed");
        check["probe"] = json!(probe);
        persist(&tmp, "verification.json", &check)?;
        self.data["verification"] = check;
        self.save()?;
        let final_name = if probe { "probe" } else { "verified" };
        let dest = self.dir.join(final_name);
        if dest.try_exists().map_err(io)? {
            // Crash after directory publication but before the final state flush.
            let existing = folder(&self.dir, final_name)?;
            guard(
                strict(&read(&existing.join("verification.json"), MIB)?)?
                    == self.data["verification"],
                HASH,
            )?;
            inventory(&existing, &reply["files"])?;
        } else {
            local_retry(|| fs::rename(&tmp, &dest))?
        }
        if probe {
            self.transition("probed", r)?;
        } else {
            self.transition("verified", r)?;
            self.event("verified",json!({"manifest":format!("remote/{}/verified/result.json",string(&self.data["run_id"])?),"job_id":self.data["job_id"]}),r)?;
        }
        Ok(())
    }
}
