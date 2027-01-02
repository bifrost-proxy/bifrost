//! A private turn can propose an operation. Only an exact user decision
//! on a delivered, unexpired offer can enter the shared approval service.
//! All channel prefixes, view triggers, draft formats and approval verbs are
//! declared by installed plugin manifests; this kernel carries zero business literals.
use super::*;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Intent {
    Help(String),
    View {
        plugin: String,
        instance: Option<String>,
        view: String,
    },
    Pending {
        plugin: String,
        instance: Option<String>,
    },
    Draft {
        plugin: String,
        instance: Option<String>,
        action: String,
        amount_field: String,
        amount: u64,
        note_field: String,
        note: String,
    },
    /// Multiple enabled plugins matched the same channel prefix; `Turn::try_run`
    /// disambiguates across authorized instances (and explicit instance IDs).
    Dispatch(Vec<Intent>),
    Decide(String, String),
}

pub(crate) fn code(s: &str) -> bool {
    s.len() == 12 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

fn active_manifests(dir: &Path) -> Vec<Manifest> {
    if !database::present(dir).unwrap_or(false) {
        return Vec::new();
    }
    let Ok(db) = open(dir) else {
        return Vec::new();
    };
    let Ok(raw) = db.catalog().and_then(|c| c.active_manifests(None)) else {
        return Vec::new();
    };
    let mut manifests: Vec<Manifest> = raw
        .into_iter()
        .filter_map(|text| serde_json::from_str::<Manifest>(&text).ok())
        .collect();
    manifests.sort_by(|a, b| a.id.cmp(&b.id));
    manifests
}

pub(crate) fn parse(dir: &Path, s: &str) -> Option<Intent> {
    let manifests = active_manifests(dir);
    parse_with_manifests(&manifests, s)
}

enum BodyMatch {
    Matched(Intent),
    MalformedDraft,
    NoMatch,
}

fn strip_draft_prefix<'a>(body: &'a str, draft_prefix: &str) -> Option<&'a str> {
    let rest = body.strip_prefix(draft_prefix)?;
    // For ASCII verbs like "redeem", require a whitespace or digit boundary so
    // an unrelated identifier such as "redeemer" is never treated as the verb.
    if draft_prefix.is_ascii()
        && !rest.is_empty()
        && !rest.starts_with(char::is_whitespace)
        && !rest.starts_with(|c: char| c.is_ascii_digit())
    {
        return None;
    }
    Some(rest)
}

fn match_body(
    manifest: &Manifest,
    channel: &manifest::ChannelPolicy,
    instance: Option<String>,
    body: &str,
) -> BodyMatch {
    for rule in &channel.views {
        if rule.keywords.iter().any(|kw| kw == body) {
            return BodyMatch::Matched(Intent::View {
                plugin: manifest.id.clone(),
                instance,
                view: rule.view.clone(),
            });
        }
    }
    if let Some(ap) = &channel.approval {
        if ap.pending_keywords.iter().any(|kw| kw == body) {
            return BodyMatch::Matched(Intent::Pending {
                plugin: manifest.id.clone(),
                instance,
            });
        }
        if let Some(after_prefix) = strip_draft_prefix(body, &ap.draft_prefix) {
            let Some((amount_text, note)) =
                after_prefix.trim_start().split_once(&ap.unit_separator)
            else {
                return BodyMatch::MalformedDraft;
            };
            let Ok(amount) = amount_text.parse::<u64>() else {
                return BodyMatch::MalformedDraft;
            };
            let note = note.trim();
            if amount < ap.amount_min
                || amount > ap.amount_max
                || amount_text != amount.to_string()
                || note.is_empty()
                || note.chars().count() > 64
                || !note
                    .chars()
                    .all(|c| c.is_alphanumeric() || " -·".contains(c))
            {
                return BodyMatch::MalformedDraft;
            }
            return BodyMatch::Matched(Intent::Draft {
                plugin: manifest.id.clone(),
                instance,
                action: ap.action.clone(),
                amount_field: ap.amount_field.clone(),
                amount,
                note_field: ap.note_field.clone(),
                note: note.to_owned(),
            });
        }
    }
    BodyMatch::NoMatch
}

fn parse_for_manifest(
    manifest: &Manifest,
    channel: &manifest::ChannelPolicy,
    tail: &str,
) -> Option<Intent> {
    // Try matching declared view/pending/draft verbs WITHOUT consuming the first
    // token as an instance ID first, so ASCII verbs like "redeem" in
    // "Points redeem 2 for book" are never misparsed as an instance ID.
    if let BodyMatch::Matched(intent) = match_body(manifest, channel, None, tail) {
        return Some(intent);
    }
    // Otherwise try treating the leading valid identifier as an explicit instance ID
    // (also handles an instance literally named "redeem" in "Points redeem redeem 2 for book").
    if let Some((tok, rest)) = tail.split_once(' ') {
        if id(tok) {
            if let BodyMatch::Matched(intent) =
                match_body(manifest, channel, Some(tok.to_owned()), rest.trim_start())
            {
                return Some(intent);
            }
        }
    }
    None
}

pub(super) fn parse_with_manifests(manifests: &[Manifest], s: &str) -> Option<Intent> {
    let s = s.trim();
    if s.is_empty() {
        return None;
    }
    if let Some((verb, key)) = s.split_once(' ') {
        if code(key)
            && manifests.iter().any(|m| {
                m.channel
                    .as_ref()
                    .and_then(|ch| ch.approval.as_ref())
                    .is_some_and(|ap| ap.verbs.contains(verb))
            })
        {
            return Some(Intent::Decide(verb.into(), key.to_ascii_lowercase()));
        }
    }

    let mut matches = Vec::new();
    let mut fallback_help: Option<String> = None;

    for manifest in manifests {
        let Some(channel) = manifest.channel.as_ref() else {
            continue;
        };
        let Some(rest) = s.strip_prefix(&channel.prefix) else {
            continue;
        };
        if !rest.is_empty() && !rest.starts_with(char::is_whitespace) {
            continue;
        }
        if fallback_help.is_none() {
            fallback_help.clone_from(&channel.help);
        }
        if s.len() > 384 || s.chars().any(char::is_control) {
            continue;
        }
        let tail = rest.trim_start();
        if let Some(intent) = parse_for_manifest(manifest, channel, tail) {
            matches.push(intent);
        }
    }

    match matches.len() {
        0 => fallback_help.map(Intent::Help),
        1 => matches.into_iter().next(),
        _ => Some(Intent::Dispatch(matches)),
    }
}

pub(crate) enum Outcome {
    Report(Lease, String),
    Message(String),
    Offer(Offer),
}
pub(crate) struct Offer {
    pub text: String,
    pub options: Vec<(String, String)>,
    pub expires: i64,
    dir: std::path::PathBuf,
    group: String,
}
impl Offer {
    pub(crate) fn delivered(self, message: &str) -> bool {
        !message.is_empty()
            && open(&self.dir)
                .and_then(|db| db.accounts()?.mark_delivered(message, &self.group, now()))
                .is_ok_and(|n| n == self.options.len())
    }
}

fn pin(db: &Store, actor: &Actor, i: &str) -> Result<String> {
    let (plugin, _, revision) = instance(db, i)?;
    let pkg = package(db, &plugin)?;
    if pkg
        .manifest
        .channel
        .as_ref()
        .and_then(|ch| ch.approval.as_ref())
        .is_none()
    {
        return Err(Error::Denied);
    }
    Ok(hash(&encode(&(
        authorization(db, actor, i)?,
        approval_witness(db, actor, i)?,
        actions::generation(db, &plugin)?,
        revision,
    ))?))
}

fn intent_target(intent: &Intent) -> Option<(&str, Option<&str>)> {
    match intent {
        Intent::View {
            plugin, instance, ..
        }
        | Intent::Pending { plugin, instance }
        | Intent::Draft {
            plugin, instance, ..
        } => Some((plugin.as_str(), instance.as_deref())),
        _ => None,
    }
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
        let candidates = match intent {
            Intent::Help(msg) => return Ok(Outcome::Message(msg)),
            Intent::Decide(verb, key) => return self.decide(&mut db, token, &binding, &verb, &key),
            Intent::Dispatch(items) => items,
            single => vec![single],
        };
        let catalog = catalog(&db, &actor)?;
        let catalog_instances = catalog["instances"].as_array().ok_or(Error::Denied)?;
        let mut resolved: Vec<(Intent, String)> = Vec::new();
        for candidate in candidates {
            let Some((plugin_id, selected)) = intent_target(&candidate) else {
                continue;
            };
            for inst in catalog_instances
                .iter()
                .filter(|v| v["plugin"] == plugin_id)
                .filter_map(|v| v["id"].as_str())
                .filter(|id| selected.is_none_or(|s| s == *id))
            {
                resolved.push((candidate.clone(), inst.to_owned()));
            }
        }
        if resolved.is_empty() {
            return Err(Error::Denied);
        }
        if resolved.len() > 1 {
            let first_plugin = intent_target(&resolved[0].0)
                .map(|(p, _)| p)
                .ok_or(Error::Denied)?;
            let same_plugin = resolved
                .iter()
                .all(|(c, _)| intent_target(c).map(|(p, _)| p) == Some(first_plugin));
            let pkg = package(&db, first_plugin)?;
            let channel_policy = pkg.manifest.channel.as_ref().ok_or(Error::Denied)?;
            let hint = if same_plugin {
                channel_policy
                    .multi_instance_hint
                    .clone()
                    .unwrap_or_else(|| {
                        format!(
                            "存在多个「{}」实例，请在前缀后注明实例名。",
                            channel_policy.prefix
                        )
                    })
            } else {
                let names = resolved
                    .iter()
                    .map(|(_, id)| id.as_str())
                    .collect::<Vec<_>>()
                    .join("、");
                format!(
                    "存在多个「{}」实例（{names}），请在前缀后注明实例名。",
                    channel_policy.prefix
                )
            };
            return Ok(Outcome::Message(hint));
        }
        let (intent, i) = resolved.into_iter().next().ok_or(Error::Denied)?;
        let plugin_id = intent_target(&intent)
            .map(|(p, _)| p.to_owned())
            .ok_or(Error::Denied)?;
        let pkg = package(&db, &plugin_id)?;
        let channel_policy = pkg.manifest.channel.as_ref().ok_or(Error::Denied)?;

        if let Intent::View { view, .. } = intent {
            let report = query_view(&mut db, token, &i, &view, None)?;
            let result = reply::select(&mut db, token, &report)?;
            return Ok(Outcome::Report(
                lease,
                result["reply_ref"].as_str().ok_or(Error::Denied)?.into(),
            ));
        }

        let ap = channel_policy.approval.as_ref().ok_or(Error::Denied)?;
        let stamp = pin(&db, &actor, &i)?;
        let mut commands = Vec::new();
        let unit = ap.unit_label.as_deref().unwrap_or("");
        let unit_spaced = if unit.is_empty() {
            String::new()
        } else {
            format!(" {unit}")
        };
        let text = match intent {
            Intent::Draft {
                action,
                amount_field,
                amount,
                note_field,
                note,
                ..
            } => {
                let mut input = serde_json::Map::new();
                input.insert(amount_field, json!(amount));
                input.insert(note_field, json!(note));
                let mut draft = json!({
                    "instance": i,
                    "command": "preview",
                    "action": action,
                    "input": input,
                    "key": hash(&encode(&(&binding, &self.event))?)
                });
                let (r, _) =
                    approval::dispatch(&mut db, token, serde_json::from_value(draft.clone())?)?;
                if r["status"] != "preview" {
                    return Err(Error::Conflict);
                }
                draft["command"] = json!("request");
                for k in ["digest", "generation", "revision"] {
                    draft[k] = r[k].clone()
                }
                commands.push((ap.verbs.request.clone(), draft));
                let hint = ap
                    .copy
                    .draft_hint
                    .as_deref()
                    .unwrap_or("提交后需审批人批准，本次不生效。");
                format!(
                    "{} · {i}\n{} {amount}{unit_spaced} · {note}\n{hint}",
                    channel_policy.prefix, ap.draft_prefix
                )
            }
            Intent::Pending { .. } => {
                let (r, _) = approval::dispatch(
                    &mut db,
                    token,
                    serde_json::from_value(json!({"instance":i,"command":"list"}))?,
                )?;
                let items = r.as_array().ok_or(Error::Denied)?;
                let mut choices = items.iter().filter(|x| {
                    x["action"] == ap.action
                        && (x["can_execute"] == true || x["can_review"] == true)
                });
                let item = choices.next();
                if items.len() >= 50 || choices.next().is_some() {
                    return Ok(Outcome::Message("申请较多，请在应用中逐项核对。".into()));
                }
                let Some(x) = item else {
                    let status = if items.iter().any(|v| v["can_cancel"] == true) {
                        ap.copy
                            .waiting_review
                            .as_deref()
                            .unwrap_or("等待审批人处理。")
                    } else {
                        ap.copy
                            .no_pending
                            .as_deref()
                            .unwrap_or("暂无需要您处理的申请。")
                    };
                    return Ok(Outcome::Message(format!(
                        "{} · {i}\n{status}",
                        channel_policy.prefix
                    )));
                };
                let (verbs, hint): (Vec<(String, &str)>, &str) = if x["can_review"] == true {
                    (
                        vec![
                            (ap.verbs.approve.clone(), "approve"),
                            (ap.verbs.reject.clone(), "reject"),
                        ],
                        ap.copy
                            .review_hint
                            .as_deref()
                            .unwrap_or("批准后仍需申请人确认执行。"),
                    )
                } else {
                    (
                        vec![(ap.verbs.execute.clone(), "execute")],
                        ap.copy
                            .execute_hint
                            .as_deref()
                            .unwrap_or("已批准，确认执行将生效。"),
                    )
                };
                for (verb, action) in verbs {
                    commands.push((verb, json!({"instance":i,"command":action,"id":x["id"]})))
                }
                let amount = x["input"][&ap.amount_field]
                    .as_u64()
                    .filter(|n| (ap.amount_min..=ap.amount_max).contains(n))
                    .ok_or(Error::Denied)?;
                let note = x["input"][&ap.note_field].as_str().ok_or(Error::Denied)?;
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
                format!(
                    "{} · {i}\n成员 {member} {} {amount}{unit_spaced}\n备注「{note}」\n{hint}",
                    channel_policy.prefix, ap.draft_prefix
                )
            }
            _ => return Err(Error::Denied),
        };
        let tx = db.write()?;
        if pin(&tx, &actor, &i)? != stamp {
            return Err(Error::Conflict);
        }
        tx.accounts()?.prune_choices(&binding, now())?;
        let group = fresh();
        let expires = now() + 300;
        let mut options = vec![];
        for (verb, data) in commands {
            let key = fresh()[..12].to_owned();
            tx.accounts()?.offer_choice(database::OfferChoice {
                code: &hash(&key),
                binding: &binding,
                instance: &i,
                stamp: &stamp,
                batch: &group,
                verb: &verb,
                data: &encode(&data)?,
                expires,
            })?;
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
        db: &mut Store,
        token: &str,
        binding: &str,
        verb: &str,
        key: &str,
    ) -> Result<Outcome> {
        let actor = authenticate(db, token)?;
        let tx = db.write()?;
        let (batch, i, stamp, data): (String, String, String, String) = tx
            .accounts()?
            .channel_choice(&hash(key), binding, now(), (self.card).as_deref(), verb)?;
        if pin(&tx, &actor, &i)? != stamp || (verb.is_empty() != self.card.is_some()) {
            return Err(Error::Denied);
        }
        let (plugin_id, _, _) = instance(&tx, &i)?;
        let pkg = package(&tx, &plugin_id)?;
        let channel_policy = pkg.manifest.channel.as_ref().ok_or(Error::Denied)?;
        let ap = channel_policy.approval.as_ref().ok_or(Error::Denied)?;
        // Commit consumption before any side effect. Lost receipts never retry a write.
        tx.accounts()?.consume_choices(&batch)?;
        tx.commit()?;
        let (receipt, _) = approval::dispatch(db, token, serde_json::from_str(&data)?)?;
        let status = match receipt["status"].as_str() {
            Some("pending") => ap
                .copy
                .status_pending
                .as_deref()
                .unwrap_or("已提交，等待审批。"),
            Some("approved") => ap
                .copy
                .status_approved
                .as_deref()
                .unwrap_or("已批准，申请人可查询进度后确认执行。"),
            Some("rejected") => ap.copy.status_rejected.as_deref().unwrap_or("已拒绝。"),
            Some("executed") => ap.copy.status_executed.as_deref().unwrap_or("已执行。"),
            _ => "请查询申请进度。",
        };
        Ok(Outcome::Message(format!(
            "{} · {i}\n{status}",
            channel_policy.prefix
        )))
    }
}
