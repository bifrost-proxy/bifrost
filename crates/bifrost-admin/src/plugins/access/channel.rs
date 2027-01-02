//! A private turn can propose an operation. Only an exact user decision
//! on a delivered, unexpired offer can enter the shared approval service.
use super::*;

pub(crate) enum Intent {
    Help,
    Reading(Option<String>),
    Report(Option<String>),
    Pending(Option<String>),
    Draft(Option<String>, u8, String),
    Decide(String, String),
}

const VERBS: [(&str, &str); 4] = [
    ("确认申请", "request"),
    ("同意", "approve"),
    ("拒绝", "reject"),
    ("确认执行", "execute"),
];
pub(crate) fn code(s: &str) -> bool {
    s.len() == 12 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

pub(crate) fn parse(s: &str) -> Option<Intent> {
    let s = s.trim();
    if let Some((verb, key)) = s.split_once(' ') {
        if code(key) && VERBS.iter().any(|(v, _)| *v == verb) {
            return Some(Intent::Decide(verb.into(), key.to_ascii_lowercase()));
        }
    }
    if let Some(tail) = s.strip_prefix("阅读记录 ") {
        return match tail.split_once(' ') {
            None if tail == "报表" => Some(Intent::Reading(None)),
            Some((i, "报表")) if id(i) => Some(Intent::Reading(Some(i.into()))),
            _ => None,
        };
    }
    let tail = s.strip_prefix("家庭积分")?.trim_start();
    if s.len() > 384 || s.chars().any(char::is_control) {
        return Some(Intent::Help);
    }
    let (instance, body) = match tail.split_once(' ') {
        Some((i, r)) if id(i) => (Some(i.to_owned()), r.trim_start()),
        _ => (None, tail),
    };
    Some(match body {
        "报表" | "余额" | "明细" => Intent::Report(instance),
        "待审批" | "申请进度" => Intent::Pending(instance),
        _ => {
            let Some((n, note)) = body
                .strip_prefix("申请兑换")
                .and_then(|x| x.trim_start().split_once("分 "))
            else {
                return Some(Intent::Help);
            };
            let Ok(units @ 1..=100) = n.parse::<u8>() else {
                return Some(Intent::Help);
            };
            let note = note.trim();
            if n != units.to_string()
                || note.is_empty()
                || note.chars().count() > 64
                || !note
                    .chars()
                    .all(|c| c.is_alphanumeric() || " -·".contains(c))
            {
                return Some(Intent::Help);
            }
            Intent::Draft(instance, units, note.to_owned())
        }
    })
}

pub(crate) enum Outcome {
    Report(Lease, String),
    Message(String),
    Offer(Offer),
}
pub(crate) struct Offer {
    pub text: String,
    pub options: Vec<(&'static str, String)>,
    pub expires: i64,
    dir: std::path::PathBuf,
    group: String,
}
impl Offer {
    pub(crate) fn delivered(self, message: &str) -> bool {
        !message.is_empty()
            && open(&self.dir)
                .and_then(|db| {
                    Ok(db.execute(
            "UPDATE channel_choices SET message=? WHERE batch=? AND message IS NULL AND expires>?",
            params![message,self.group,now()])?)
                })
                .is_ok_and(|n| n == self.options.len())
    }
}
fn pin(db: &Connection, actor: &Actor, i: &str) -> Result<String> {
    let (plugin, _, revision) = instance(db, i)?;
    if plugin != "family" {
        return Err(Error::Denied);
    }
    Ok(hash(&encode(&(
        authorization(db, actor, i)?,
        approval_witness(db, actor, i)?,
        actions::generation(db, &plugin)?,
        revision,
    ))?))
}

pub(crate) struct Turn {
    pub dir: std::path::PathBuf,
    pub provider: String,
    pub member: String,
    pub session: String,
    pub chat: String,
    pub event: String,
    pub card: Option<String>,
}

impl Turn {
    pub(crate) fn run(self, intent: Intent) -> Outcome {
        self.try_run(intent).unwrap_or_else(|_| {
            Outcome::Message(
                "未能确认操作。请核对授权和申请进度，过期或已用的确认不能重用。".into(),
            )
        })
    }
    fn try_run(self, intent: Intent) -> Result<Outcome> {
        let lease = manager_lease(&self.dir, &self.provider, &self.member, &self.session)
            .ok_or(Error::Denied)?;
        let mut db = open(&self.dir)?;
        let token = &lease.token;
        let actor = authenticate(&db, token)?;
        let binding = hash(&encode(&(
            &self.provider,
            &self.member,
            &self.chat,
            &self.session,
        ))?);
        let selected = match &intent {
            Intent::Help => {
                return Ok(Outcome::Message(
                    concat!(
                        "请单独发送「家庭积分 报表」「家庭积分 申请兑换2分 阅读」",
                        "或「家庭积分 申请进度」。有多个家庭时请在家庭积分后注明实例名。"
                    )
                    .into(),
                ))
            }
            Intent::Reading(i) | Intent::Report(i) | Intent::Pending(i) | Intent::Draft(i, ..) => i,
            Intent::Decide(verb, key) => return self.decide(&mut db, token, &binding, verb, key),
        };
        let reading = matches!(intent, Intent::Reading(_));
        let catalog = catalog(&db, &actor)?;
        let mut instances = catalog["instances"]
            .as_array()
            .ok_or(Error::Denied)?
            .iter()
            .filter(|v| v["plugin"] == if reading { "reading" } else { "family" })
            .filter_map(|v| v["id"].as_str())
            .filter(|i| selected.as_deref().is_none_or(|s| s == *i));
        let i = instances.next().ok_or(Error::Denied)?;
        if instances.next().is_some() {
            return Ok(Outcome::Message(if reading {
                "请注明阅读实例，例如「阅读记录 books 报表」。".into()
            } else {
                "有多个家庭，请注明实例，例如「家庭积分 home 报表」。".into()
            }));
        }
        let stamp = if reading {
            String::new()
        } else {
            pin(&db, &actor, i)?
        };
        let mut commands = Vec::new();
        let text = match intent {
            Intent::Reading(_) | Intent::Report(_) => {
                let report = query_view(&mut db, token, i, "report", None)?;
                let result = reply::select(&mut db, token, &report)?;
                return Ok(Outcome::Report(
                    lease,
                    result["reply_ref"].as_str().ok_or(Error::Denied)?.into(),
                ));
            }
            Intent::Draft(_, units, note) => {
                let mut draft = json!({"instance":i,"command":"preview","action":"debit","input":{"units":units,"note":note},"key":hash(&encode(&(&binding,&self.event))?)});
                let (r, _) =
                    approval::dispatch(&mut db, token, serde_json::from_value(draft.clone())?)?;
                if r["status"] != "preview" {
                    return Err(Error::Conflict);
                }
                draft["command"] = json!("request");
                for k in ["digest", "generation", "revision"] {
                    draft[k] = r[k].clone()
                }
                commands.push((VERBS[0].0, draft));
                format!("家庭积分 · {i}\n申请兑换 {units} 分 · {note}\n提交后需其他家长批准，本次不扣分。")
            }
            Intent::Pending(_) => {
                let (r, _) = approval::dispatch(
                    &mut db,
                    token,
                    serde_json::from_value(json!({"instance":i,"command":"list"}))?,
                )?;
                let items = r.as_array().ok_or(Error::Denied)?;
                let mut choices = items.iter().filter(|x| {
                    x["action"] == "debit" && (x["can_execute"] == true || x["can_review"] == true)
                });
                let item = choices.next();
                if items.len() >= 50 || choices.next().is_some() {
                    return Ok(Outcome::Message("申请较多，请在应用中逐项核对。".into()));
                }
                let Some(x) = item else {
                    let status = if items.iter().any(|v| v["can_cancel"] == true) {
                        "等待其他家长审批。"
                    } else {
                        "暂无需要您处理的积分申请。"
                    };
                    return Ok(Outcome::Message(format!("家庭积分 · {i}\n{status}")));
                };
                let (verbs, hint) = if x["can_review"] == true {
                    (&VERBS[1..3], "批准后仍需本人执行。")
                } else {
                    (&VERBS[3..], "已批准，确认执行将扣分。")
                };
                for &(verb, action) in verbs {
                    commands.push((verb, json!({"instance":i,"command":action,"id":x["id"]})))
                }
                let units = x["input"]["units"]
                    .as_u64()
                    .filter(|n| (1..=100).contains(n))
                    .ok_or(Error::Denied)?;
                let note = x["input"]["note"].as_str().ok_or(Error::Denied)?;
                if note.chars().count() > 64
                    || !note
                        .chars()
                        .all(|c| c.is_alphanumeric() || " -·".contains(c))
                {
                    return Ok(Outcome::Message("请在应用中核对完整申请备注。".into()));
                }
                let member = x["member"]
                    .as_str()
                    .and_then(|s| s.get(..8))
                    .ok_or(Error::Denied)?;
                format!("家庭积分 · {i}\n成员 {member} 申请兑换 {units} 分\n备注「{note}」\n{hint}")
            }
            _ => return Err(Error::Denied),
        };
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if pin(&tx, &actor, i)? != stamp {
            return Err(Error::Conflict);
        }
        tx.execute_batch("CREATE TABLE IF NOT EXISTS channel_choices(code TEXT PRIMARY KEY, binding TEXT, instance TEXT, stamp TEXT, batch TEXT, verb TEXT, data TEXT, expires INTEGER, message TEXT)")?;
        tx.execute(
            "DELETE FROM channel_choices WHERE binding=? OR expires<=?",
            params![binding, now()],
        )?;
        let group = fresh();
        let expires = now() + 300;
        let mut options = vec![];
        for (verb, data) in commands {
            let key = fresh()[..12].to_owned();
            tx.execute(
                "INSERT INTO channel_choices VALUES(?,?,?,?,?,?,?,?,NULL)",
                params![
                    hash(&key),
                    binding,
                    i,
                    stamp,
                    group,
                    verb,
                    encode(&data)?,
                    expires
                ],
            )?;
            options.push((verb, key));
        }
        tx.commit()?;
        Ok(Outcome::Offer(Offer {
            text,
            options,
            expires,
            dir: self.dir,
            group,
        }))
    }

    fn decide(
        &self,
        db: &mut Connection,
        token: &str,
        binding: &str,
        verb: &str,
        key: &str,
    ) -> Result<Outcome> {
        let actor = authenticate(db, token)?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let (batch,i,stamp,data):(String,String,String,String)=tx.query_row(
                    "SELECT batch,instance,stamp,data FROM channel_choices WHERE code=? AND binding=? AND expires>? AND message IS NOT NULL AND (? IS NULL OR message=?) AND (?='' OR verb=?)",
                    params![hash(key),binding,now(),self.card,self.card,verb,verb],|r| Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?)))?;
        if pin(&tx, &actor, &i)? != stamp || (verb.is_empty() != self.card.is_some()) {
            return Err(Error::Denied);
        }
        // Commit consumption before any side effect. Lost receipts never retry a write.
        tx.execute("DELETE FROM channel_choices WHERE batch=?", [batch])?;
        tx.commit()?;
        let (receipt, _) = approval::dispatch(db, token, serde_json::from_str(&data)?)?;
        let status = match receipt["status"].as_str() {
            Some("pending") => "已提交，等待其他家长审批。",
            Some("approved") => "已批准，尚未扣分。申请人可查询申请进度后确认执行。",
            Some("rejected") => "已拒绝，未扣分。",
            Some("executed") => "已执行。发送「家庭积分 报表」查看余额。",
            _ => "请查询申请进度。",
        };
        Ok(Outcome::Message(format!("家庭积分 · {i}\n{status}")))
    }
}
