use super::*;
use tokio::time::sleep;

struct Runtime {
    p: profile::Profile,
    exit: Option<Arc<Exit>>,
    private: Option<PrivateTransport>,
}
struct ModeConfig<'a> {
    mode: &'a str,
    direct: Vec<ipnet::IpNet>,
}
impl ModeConfig<'_> {
    async fn prepare(
        &self,
        mut p: profile::Profile,
        current: Option<&profile::Profile>,
    ) -> io::Result<Runtime> {
        if self.mode == "private" {
            if p.keys.is_none() || !self.direct.is_empty() {
                return Err(bad());
            }
            return Ok(Runtime {
                private: Some(PrivateTransport::attach(&mut p)),
                p,
                exit: None,
            });
        }
        if let Some(old) = current {
            // Never re-resolve a hostname or select the new TUN as the uplink mid-trial.
            p.uplink = old.uplink;
            if let Some(index) = p.uplink {
                p.plan.paths.pin(&old.plan.paths, index)?;
            }
            p.host = old.host.clone();
            p.gateway.as_mut().ok_or_else(bad)?.host =
                old.gateway.as_ref().ok_or_else(bad)?.host.clone();
        }
        let split = routes::Split::new(self.mode == "smart", self.direct.clone())?;
        let exit = Exit::open(&mut p, split, self.mode).await?;
        Ok(Runtime {
            p,
            exit: Some(Arc::new(exit)),
            private: None,
        })
    }
}
enum Step {
    Try(Box<(Version, Runtime)>),
    Rollback,
}
impl State {
    pub async fn connect(
        mut self,
        dir: &Path,
        opts: &Options,
        mode: &str,
        direct: Vec<ipnet::IpNet>,
    ) -> io::Result<String> {
        let config = ModeConfig { mode, direct };
        let current = self.start(&config).await?;
        let (devices, _guards, name) = if current.exit.is_some() {
            open_adapters::<tun_rs::AsyncDevice>(&current.p, routes::change).await?
        } else {
            let (dev, name) = tunnel::adapter_for::<tun_rs::AsyncDevice>(
                current.p.ip,
                false,
                None,
                current.p.mtu,
            )
            .await?;
            (vec![dev], vec![], name)
        };
        self.run(config, current, dir, opts, &devices, &name).await
    }

    async fn start(&mut self, config: &ModeConfig<'_>) -> io::Result<Runtime> {
        let active = match self.assemble(self.saved.active.as_ref(), false) {
            Ok(p) => config.prepare(p, None).await,
            Err(e) => Err(e),
        };
        match active {
            Ok(v) => Ok(v),
            Err(_) if self.saved.active.is_some() => {
                let next = config
                    .prepare(self.assemble(self.saved.previous.as_ref(), false)?, None)
                    .await?;
                self.saved.isolated = Some(self.saved.generation());
                self.saved.active = self.saved.previous.take();
                self.saved.rules = None;
                self.saved.report(Outcome::RolledBack);
                self.persist(&self.saved)?;
                Ok(next)
            }
            Err(e) => Err(e),
        }
    }
    async fn run(
        mut self,
        config: ModeConfig<'_>,
        mut current: Runtime,
        dir: &Path,
        opts: &Options,
        devices: &[impl Link],
        name: &str,
    ) -> io::Result<String> {
        if let Some(g) = self.saved.pending.take() {
            self.saved.isolated = Some(g);
            self.saved.report(Outcome::RolledBack);
            self.persist(&self.saved)?;
        }
        let mut trial = None;
        let mut fallback = None;
        self.display("checking");
        loop {
            let Runtime {
                ref p,
                ref exit,
                ref mut private,
            } = current;
            let step = if let Some(exit) = exit {
                tokio::select! {
                r=run_public(dir,p,opts,exit,devices,name)=>return r,
                r=self.watch(&config,p,Some(exit),Transport::Proxy(exit.gateway.as_deref().ok_or_else(bad)?),&mut trial)=>r
                }
            } else {
                let pipe = private.take().ok_or_else(bad)?;
                tokio::select! {
                r=control::serve(dir,p,opts,&devices[0],name)=>return r.map(|_|String::new()),
                r=self.watch(&config,p,None,Transport::Private(pipe),&mut trial)=>r
                }
            };
            match step {
                Step::Try(next) => {
                    let (version, next) = *next;
                    if current.exit.is_none() {
                        current.private = Some(PrivateTransport::attach(&mut current.p));
                    }
                    fallback = Some(current);
                    trial = Some(version);
                    current = next;
                }
                Step::Rollback => {
                    current = fallback.take().ok_or_else(bad)?;
                    trial = None;
                }
            }
        }
    }

    async fn flush(&mut self, t: &mut Transport<'_>) {
        if let Some(r) = self.saved.receipt.clone() {
            if t.request(Request::Receipt(r)).await.is_ok() {
                self.saved.receipt = None;
                let _ = self.persist(&self.saved);
            }
        }
    }
    async fn watch(
        &mut self,
        config: &ModeConfig<'_>,
        p: &profile::Profile,
        exit: Option<&Arc<Exit>>,
        mut t: Transport<'_>,
        trial: &mut Option<Version>,
    ) -> Step {
        if let Some(candidate) = trial.take() {
            let result = timeout(Duration::from_secs(60), async {
                for _ in 0..2 {
                    if Some(&t.manifest().await?) != self.saved.latest.as_ref() {
                        return Err(bad());
                    }
                    sleep(Duration::from_millis(500)).await;
                }
                while p.keys.is_some()
                    && !p.private_ready.load(std::sync::atomic::Ordering::Acquire)
                {
                    sleep(Duration::from_millis(100)).await;
                }
                self.commit(candidate)
            })
            .await;
            if !matches!(result, Ok(Ok(()))) {
                self.saved.isolated = self.saved.pending.take();
                self.saved.report(Outcome::RolledBack);
                let _ = self.persist(&self.saved);
                self.display("rolled_back");
                return Step::Rollback;
            }
            self.display("applied");
            self.flush(&mut t).await;
        }
        let mut failures = 0u32;
        let mut ticket = None;
        loop {
            let outcome = self.check(config, p, exit, &mut t).await;
            // The manifest is authoritative. A manual request wakes this worker
            // instead of racing it with a second writer or bypassing Off mode.
            let mut result = if outcome.is_ok() { Ok(()) } else { Err(bad()) };
            if outcome.is_err() && self.saved.latest.is_none() {
                if let Some(exit) = exit {
                    result = refresh(p, exit).await;
                }
            }
            if let Some(id) = ticket.take() {
                p.plan.updates.finish(id, result, |()| {});
            }
            let seconds = match outcome {
                Ok(Some(next)) => return Step::Try(Box::new(next)),
                Ok(None) => {
                    failures = 0;
                    self.saved
                        .latest
                        .as_ref()
                        .map_or(900, |m| m.interval_seconds)
                }
                Err(_) => {
                    if self.saved.latest.is_none() {
                        self.display("legacy");
                        900
                    } else {
                        failures += 1;
                        self.display("retrying");
                        (15u32 << failures.min(5)).min(300)
                    }
                }
            };
            let delay = Duration::from_secs(u64::from(
                seconds + rand::random::<u32>() % (seconds / 10 + 1),
            ));
            if exit.is_some() {
                if let Ok(id) = timeout(delay, p.plan.updates.next()).await {
                    ticket = Some(id);
                } else {
                    p.plan.updates.request("timer");
                    ticket = Some(p.plan.updates.next().await);
                }
            } else {
                sleep(delay).await;
            }
        }
    }
    fn commit(&mut self, candidate: Version) -> io::Result<()> {
        let mut saved = self.saved.clone();
        saved.previous = saved.active.replace(candidate);
        saved.pending = None;
        saved.rules = None;
        saved.isolated = None;
        saved.report(Outcome::Applied);
        self.persist(&saved)?;
        self.saved = saved;
        Ok(())
    }
    async fn check(
        &mut self,
        config: &ModeConfig<'_>,
        p: &profile::Profile,
        exit: Option<&Arc<Exit>>,
        t: &mut Transport<'_>,
    ) -> io::Result<Option<(Version, Runtime)>> {
        let m = t.manifest().await?;
        let changed = Some(&m) != self.saved.latest.as_ref();
        self.saved.observe(&m)?;
        self.flush(t).await;
        let g = m.generation;
        match m.mode {
            Mode::Off => {
                if let Some(exit) = exit {
                    self.saved.rules = Some(exit.snapshot.read().unwrap().1.clone());
                }
                self.display("off")
            }
            Mode::RulesOnly => {
                if let Some(exit) = exit {
                    let source = self.assemble(self.saved.active.as_ref(), true)?;
                    source.plan.paths.pin(&exit.plan.paths, exit.index)?;
                    let next = source
                        .plan
                        .load(exit.gateway.as_deref().ok_or_else(bad)?)
                        .await?;
                    self.saved.rules = Some(next.1.clone());
                    *exit.snapshot.write().unwrap() = next;
                }
                self.display("rules_only");
            }
            Mode::Full if g == self.saved.generation() => self.display("applied"),
            Mode::Full if Some(g) == self.saved.isolated => {
                self.display(match self.saved.outcome {
                    Some(Outcome::Rejected) => "rejected",
                    _ => "rolled_back",
                })
            }
            Mode::Full => {
                // A different device may have advanced the global revision.
                // Keep existing connections when the effective profile is unchanged.
                if self.saved.rules.is_none() {
                    if let Some(active) = &mut self.saved.active {
                        if wire::digest(&serde_json::to_vec(&active.snapshot)?) == m.digest {
                            active.generation = g;
                            self.saved.isolated = None;
                            self.saved.report(Outcome::Applied);
                            self.persist(&self.saved)?;
                            self.display("applied");
                            self.flush(t).await;
                            return Ok(None);
                        }
                    }
                }
                let raw = t.request(Request::Snapshot(g)).await?;
                if wire::digest(&raw) != m.digest {
                    return Err(bad());
                }
                let version = Version {
                    generation: g,
                    snapshot: serde_json::from_slice(&raw).map_err(|_| bad())?,
                };
                let candidate = match self.assemble(Some(&version), false) {
                    Ok(v) => v,
                    Err(_) => {
                        self.saved.isolated = Some(g);
                        self.saved.report(Outcome::Rejected);
                        self.display("rejected");
                        self.persist(&self.saved)?;
                        self.flush(t).await;
                        return Ok(None);
                    }
                };

                match timeout(Duration::from_secs(15), config.prepare(candidate, Some(p))).await {
                    Ok(Ok(next)) => {
                        self.saved.pending = Some(g);
                        self.persist(&self.saved)?;
                        self.display("testing");
                        return Ok(Some((version, next)));
                    }
                    _ => {
                        self.saved.isolated = Some(g);
                        self.saved.report(Outcome::RolledBack);
                        self.display("rolled_back");
                    }
                }
            }
        }
        if changed && m.mode != Mode::Full {
            self.saved.report(Outcome::Unchanged);
        }
        self.persist(&self.saved)?;
        self.flush(t).await;
        Ok(None)
    }
}
async fn refresh(p: &profile::Profile, exit: &Exit) -> io::Result<()> {
    let next = p
        .plan
        .load(exit.gateway.as_deref().ok_or_else(bad)?)
        .await?;
    *exit.snapshot.write().unwrap() = next;
    Ok(())
}

#[cfg(test)]
mod tests;
