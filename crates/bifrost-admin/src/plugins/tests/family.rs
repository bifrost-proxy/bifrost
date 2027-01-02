use super::*;

fn lease_token(lease: &access::Lease) -> String {
    let mut env = std::collections::BTreeMap::new();
    lease.attach(&mut env, None);
    env.remove("BIFROST_PLUGIN_AGENT_TOKEN").unwrap()
}

fn family_package() -> Value {
    let manifest: Value = serde_json::from_str(include_str!(
        "../../../../../examples/plugins/family/manifest.json"
    ))
    .unwrap();
    json!({
        "manifest":manifest,
        "script":include_str!("../../../../../examples/plugins/family/main.js"),
        "react":include_str!("../../../../../examples/plugins/family/view.js")
    })
}

#[test]
fn offline_family_verification_checks_tree_even_if_examples_only_query_summary() {
    let mut package = family_package();
    let cases = json!([{"action":"summary","input":{},
        "expect":{"balance":0,"mine":0,"total":0,"rows":[],"reminders":0}}]);
    let check = |pkg| verify_package(pkg, Some(cases.clone()), 0);
    let result = check(package.clone()).unwrap();
    assert_eq!(result["passed"], 1);
    assert_eq!(result["isolated"], true);
    // A valid script can still produce an invalid report at query time.
    let original = package["script"].as_str().unwrap();
    let invalid = "report() { return {tree: {title:'bad',children:[{type:'Script'}]}}; }";
    package["script"] = json!(format!("({{ ...({original}), {invalid} }})"));
    verify_package(package.clone(), None, 0).unwrap();
    assert!(check(package).is_err());
}

fn family() -> Lab {
    let dir = tempfile::tempdir().unwrap();
    let key = initialize(dir.path()).unwrap();
    let lab = Lab { dir, key };
    lab.ok(json!({"op":"install","package":family_package()}));
    lab.ok(json!({"op":"create","plugin":"family","space":"demo","instance":"home"}));
    lab.ok(
        json!({"op":"space","command":"role","space":"demo","role":"parent","plugin":"family",
        "permissions":["browse","redeem","manage","review"]}),
    );
    lab.ok(
        json!({"op":"space","command":"assign","space":"demo","subject":"alex","role":"parent"}),
    );
    let preview = lab.ok(
        json!({"op":"space","command":"bind","space":"demo","subject":"alex",
        "provider":"local","member":"guest"}),
    );
    lab.ok(json!({"op":"space","command":"confirm","challenge":preview["challenge"]}));
    lab
}

#[test]
fn family_reminder_outlives_manager_but_not_revocation() {
    // The new process has no session objects, credentials or test-owned data
    // except the on-disk queue and its synthetic Space.
    const MARKER: &str = ".family-reminder-test";
    if let Ok(time) = std::env::var("BIFROST_TEST_FAMILY_TICK") {
        let time = time.parse().unwrap();
        let dir = std::env::current_dir().unwrap();
        assert!(dir.join(MARKER).is_file());
        let mut db = open(&dir).unwrap();
        assert!(jobs::tick_at(&mut db, time).unwrap());
        assert!(!jobs::tick_at(&mut db, time + 60).unwrap());
        return;
    }
    let lab = family();
    let dir = lab.dir.path();
    let summary = json!({"op":"run","instance":"home","action":"summary","input":{}});
    let due = now() + 1800;
    let submit = |key: &str| json!({"op":"run","instance":"home","action":"reminder","key":key,"input":{"at":due}});
    let show = |id: &Value| json!({"op":"jobs","command":"show","instance":"home","job":id});
    let grant = |command: &str| json!({"op":"jobs","instance":"home","command":command,"capability":"reminder","delegate_seconds":3600});
    let mut request = grant("grant");
    request["confirm"] = lab.ok(grant("preview"))["confirm"].clone();
    lab.ok(request);
    lab.ok(json!({"op":"events","command":"subscribe","instance":"home","topic":"family.reminder","action":"receive"}));
    let lease = access::manager_lease(dir, "local", "guest", "turn").unwrap();
    let token = lease_token(&lease);
    let worker = access::worker_lease(dir, &token, "local", "turn", "task").unwrap();
    let read_only = lease_token(&worker);
    assert_eq!(
        call(dir, &read_only, summary.clone()).unwrap()["output"]["reminders"],
        0
    );
    assert!(call(dir, &read_only, submit("worker")).is_err());
    assert!(call(
        dir,
        &read_only,
        json!({"op":"approval","command":"request","instance":"home",
        "action":"debit","key":"denied","input":{"units":1,"note":"test"}})
    )
    .is_err());
    drop(worker);
    let first = call(dir, &token, submit("keep")).unwrap();
    assert_eq!(first, call(dir, &token, submit("keep")).unwrap());
    let keep = &first["jobs"][0];
    let stop = &call(dir, &token, submit("stop")).unwrap()["jobs"][0];
    drop(lease);
    assert!(call(dir, &token, summary.clone()).is_err());
    for id in [keep, stop] {
        let preview = lab.ok(show(id));
        assert_eq!(preview["status"], "pending");
        lab.ok(json!({"op":"jobs","command":"approve","instance":"home","job":id,"confirm":preview["confirm"]}));
    }
    lab.ok(json!({"op":"jobs","command":"undelegate","instance":"home","job":stop}));
    assert_eq!(lab.ok(show(stop))["status"], "cancelled");
    // Simulate the scheduled wake-up after an interrupted delivery.
    let db = open(dir).unwrap();
    assert_eq!(db.fixture().execute("UPDATE async_jobs SET status='running',ready=due+30,lease='lost',attempts=1 WHERE status='queued'",[]).unwrap(),1);
    drop(db);
    std::fs::write(dir.join(MARKER), []).unwrap();
    let status = std::process::Command::new(std::env::current_exe().unwrap())
        .env("BIFROST_TEST_FAMILY_TICK", (due + 40).to_string())
        .current_dir(dir)
        .args([
            "--exact",
            "plugins::tests::family::family_reminder_outlives_manager_but_not_revocation",
        ])
        .status()
        .unwrap();
    assert!(status.success());
    assert_eq!(lab.ok(show(keep))["status"], "succeeded");
    assert_eq!(lab.ok(summary)["output"]["reminders"], 1);
    assert!(!jobs::tick(&mut open(dir).unwrap()).unwrap());
}

#[test]
fn family_tree_uses_the_visible_query_only() {
    let lab = family();
    let dir = lab.dir.path();
    let lease = access::manager_lease(dir, "local", "guest", "turn").unwrap();
    let token = lease_token(&lease);
    let query = json!({"op":"view","instance":"home","view":"report"});
    let report = call(dir, &token, query.clone()).unwrap();
    let children = &report["output"]["tree"]["children"];
    assert_eq!(children[1]["items"][0]["value"], "0");
    assert_eq!(children[2]["rows"], json!([]));
    for (k, v) in [
        ("view", "cards"),
        ("view", "debit"),
        ("generation", "stale"),
        ("member", "other"),
        ("recipient", "any"),
    ] {
        let mut bad = query.clone();
        bad[k] = json!(v);
        assert!(call(dir, &token, bad).is_err());
    }
    for node in [
        json!({"type":"Script"}),
        json!({"type":"Text","style":"body","text":"https://invalid"}),
    ] {
        assert!(crate::im_gateway::view_preview::normalize_tree(
            &json!({"title":"test","children":[node]})
        )
        .is_err());
    }
    drop(lease);
    assert!(call(dir, &token, query).is_err());
}

// Bind an independent browser identity and a private Manager identity to one
// subject, then write on both sides before resolving the shared report.
pub(crate) fn selected_report(provider: &str, user: &str) -> (TempDir, access::Lease, String) {
    let lab = family();
    let bind = |provider: &str, user: &str| {
        let ticket=lab.ok(json!({"op":"space","command":"bind","space":"demo","subject":"alex","provider":provider,"member":user}));
        lab.ok(json!({"op":"space","command":"confirm","challenge":ticket["challenge"]}))["token"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    let web = bind("browser", "me");
    bind(provider, user);
    let dir = lab.dir.path();
    let lease = access::manager_lease(dir, provider, user, "turn").unwrap();
    let token = lease_token(&lease);
    let detail = call(dir, &token, json!({"op":"describe","instance":"home"})).unwrap();
    assert_eq!(detail["react"], "");
    let report = json!({"op":"view","instance":"home","view":"report"});
    let request = json!({"op":"view","instance":"home","view":"report","reply":true});
    assert!(call(dir, &web, request.clone()).is_err());
    let worker = access::worker_lease(dir, &token, provider, "turn", "task").unwrap();
    assert!(call(dir, &lease_token(&worker), request.clone()).is_err());
    for (key, who, other, points) in [("web", &web, &token, 7), ("im", &token, &web, 14)] {
        let award = json!({"op":"run","instance":"home","action":"award","input":{"member":detail["member"],"units":7,"note":"Reading","private":"Private field"},"key":key});
        assert_eq!(
            call(dir, who, award.clone()).unwrap(),
            call(dir, other, award).unwrap()
        );
        let value = call(dir, other, report.clone()).unwrap();
        assert_eq!(
            value["output"]["tree"]["children"][1]["items"][0]["value"],
            points.to_string()
        );
        assert!(!value.to_string().contains("Private field"));
    }
    let selected = call(dir, &token, request).unwrap();
    assert_eq!(selected.as_object().unwrap().len(), 1);
    (
        lab.dir,
        lease,
        selected["reply_ref"].as_str().unwrap().to_owned(),
    )
}

#[test]
fn plugin_reply_binding_and_stale_results_fail_closed() {
    for mode in [
        "provider",
        "actor",
        "session",
        "forged",
        "expired",
        "revoked",
        "during",
        "changed",
        "reselected",
        "ok",
    ] {
        let (dir, lease, reference) = selected_report("mock", "someone");
        let token = lease_token(&lease);
        let disable = || {
            let db = open(dir.path()).unwrap();
            db.fixture()
                .execute("UPDATE definitions SET enabled=0 WHERE plugin='family'", [])
                .unwrap();
        };
        if mode == "revoked" {
            disable();
        }
        if mode == "changed" {
            let member = call(
                dir.path(),
                &token,
                json!({"op":"describe","instance":"home"}),
            )
            .unwrap()["member"]
                .clone();
            call(
                dir.path(),
                &token,
                json!({"op":"run","instance":"home","action":"award",
                "input":{"member":member,"units":1,"note":"New entry","private":"Private field"},"key":"new"}),
            )
            .unwrap();
        }
        if mode == "expired" {
            open(dir.path())
                .unwrap()
                .fixture()
                .execute(
                    "UPDATE credentials SET expires=0 WHERE hash=?",
                    [access::hash(&token)],
                )
                .unwrap();
        }
        let tree = lease.render_reply(
            if mode == "provider" { "other" } else { "mock" },
            if mode == "actor" { "bad" } else { "someone" },
            if mode == "session" { "old" } else { "turn" },
            if mode == "forged" {
                "forged"
            } else {
                &reference
            },
            |v| {
                assert_ne!(mode, "changed", "stale reports must never reach layout");
                if mode == "during" {
                    disable();
                }
                if mode == "reselected" {
                    let next = call(
                        dir.path(),
                        &token,
                        json!({"op":"view","instance":"home","view":"report","reply":true}),
                    )
                    .unwrap();
                    assert_ne!(next["reply_ref"], reference);
                }
                Some(v)
            },
        );
        assert_eq!(tree.is_some(), mode == "ok", "{mode}");
        assert!(call(dir.path(), &token, json!({"op":"list"})).is_err());
    }
}

const TEST_CSRF: &str = "test-csrf-token-value";

#[derive(Clone, Default)]
struct AppClient {
    cookie: String,
    sid: String,
}
impl AppClient {
    fn app(&mut self, lab: &Lab, key: Option<&str>, request: Value) -> Result<Value> {
        self.app_for(
            lab,
            "family",
            "https://example.test",
            TEST_CSRF,
            key,
            request,
        )
    }
    fn app_for(
        &mut self,
        lab: &Lab,
        plugin: &str,
        origin: &str,
        csrf: &str,
        key: Option<&str>,
        request: Value,
    ) -> Result<Value> {
        let host = origin.split_once("://").map_or("", |(_, h)| h);
        let req = Request::builder()
            .uri("/_bifrost/api/plugins/app")
            .header("origin", origin)
            .header("host", host)
            .header("cookie", &self.cookie)
            .header("x-bifrost-app-session", &self.sid)
            .header("x-bifrost-csrf", csrf)
            .header("content-type", "application/json")
            .body(())
            .unwrap();
        let (value, _, cookie) = access::app::run(
            &mut open(lab.dir.path())?,
            access::app::Browser::read(&req, TEST_CSRF, Some("127.0.0.1"))?,
            key,
            &serde_json::to_vec(&json!({"plugin":plugin,"request":request}))?,
        )?;
        if let Some(header) = cookie {
            let set = header.to_str().unwrap();
            assert!(set.contains("HttpOnly; SameSite=Strict; Secure"));
            self.cookie = set.split(';').next().unwrap().into();
            self.sid = value["id"].as_str().unwrap_or("").into();
        }
        Ok(value)
    }
}
#[test]
fn browser_app_login_replaces_and_revokes_only_the_bound_browser() {
    let lab = family();
    let bound=lab.ok(json!({"op":"space","command":"bind","space":"demo","subject":"alex","provider":"site","member":"parent"}));
    let claim = lab.ok(json!({"op":"space","command":"confirm","challenge":bound["challenge"]}));
    let key = claim["token"].as_str();
    let mut a = AppClient::default();
    let mut b = a.clone();
    let login = json!({"command":"login","instance":"home"});
    assert!(a.app(&lab, Some(&lab.key), login.clone()).is_err());
    // Real CSRF token validation rejects empty or forged tokens like "1".
    for bad_csrf in ["", "1", "wrong-token"] {
        assert!(a
            .app_for(
                &lab,
                "family",
                "https://example.test",
                bad_csrf,
                key,
                login.clone(),
            )
            .is_err());
    }
    a.app(&lab, key, login.clone()).unwrap();
    let mut old = a.clone();
    a.app(&lab, key, login.clone()).unwrap();
    let resume = json!({"command":"resume"});
    assert!(old.app(&lab, None, resume.clone()).is_err());
    b.app(&lab, key, login).unwrap();
    let devices = json!({"command":"devices","instance":"home"});
    assert_eq!(
        a.app(&lab, None, devices.clone()).unwrap()["devices"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    old.cookie = a.cookie.clone();
    assert!(old.app(&lab, None, devices).is_err());
    a.app(
        &lab,
        None,
        json!({"command":"revoke","instance":"home","id":b.sid}),
    )
    .unwrap();
    assert!(b.app(&lab, None, resume.clone()).is_err());
    // Business member sessions are decoupled from host Admin session cookies
    // (rotating/clearing Admin cookie does not break member sessions; a different origin still fails).
    let mut rotated_admin = a.clone();
    rotated_admin
        .cookie
        .push_str("; bifrost_admin_session=changed");
    assert!(rotated_admin.app(&lab, None, resume.clone()).is_ok());
    assert!(a
        .app_for(
            &lab,
            "family",
            "https://other.example.test",
            TEST_CSRF,
            None,
            resume.clone(),
        )
        .is_err());
    lab.ok(json!({"op":"space","command":"unbind","binding":claim["binding"]}));
    assert!(a.app(&lab, None, resume).is_err());
}
#[test]
fn browser_app_invite_requires_live_distinct_scoped_members() {
    let lab = family();
    let call = |v| lab.ok(v);
    call(
        json!({"op":"space","command":"role","space":"demo","role":"child","plugin":"family","permissions":["browse","redeem"]}),
    );
    call(json!({"op":"space","command":"assign","space":"demo","role":"child","subject":"casey"}));
    call(json!({"op":"create","space":"demo","instance":"other","plugin":"family"}));
    let b = call(
        json!({"op":"space","command":"bind","space":"demo","subject":"alex","provider":"site","member":"parent"}),
    );
    let key = call(json!({"op":"space","command":"confirm","challenge":b["challenge"]}));
    let mut p = AppClient::default();
    p.app(
        &lab,
        key["token"].as_str(),
        json!({"command":"login","instance":"home"}),
    )
    .unwrap();
    let invite = json!({"command":"invite","instance":"home","subject":"casey"});
    let issue = |p: &mut AppClient| json!({"command":"claim","code":p.app(&lab,None,invite.clone()).unwrap()["code"]});
    let expired = issue(&mut p);
    let db = open(lab.dir.path()).unwrap();
    db.fixture()
        .execute("UPDATE app_invites SET expires=0", [])
        .unwrap();
    let mut child = AppClient::default();
    assert!(child.app(&lab, None, expired).is_err());
    let first = issue(&mut p);
    let current = issue(&mut p);
    assert!(child.app(&lab, None, first).is_err());
    child.app(&lab, None, current.clone()).unwrap();
    assert!(child.app(&lab, None, current).is_err());
    let invoke = |v| json!({"command":"invoke","operation":v});
    let list = child.app(&lab, None, invoke(json!({"op":"list"}))).unwrap();
    assert_eq!(list["instances"].as_array().unwrap().len(), 1);
    assert!(child
        .app(
            &lab,
            None,
            invoke(json!({"op":"describe","instance":"other"}))
        )
        .is_err());
    assert!(child
        .app(&lab, None, invoke(json!({"op":"audit"})))
        .is_err());
    assert!(child.app(&lab, None, invite.clone()).is_err());
    assert!(p.app(&lab, None, invite).is_err());
    call(
        json!({"op":"space","command":"override","space":"demo","subject":"alex","instance":"home","permissions":["browse"]}),
    );
    assert!(child.app(&lab, None, json!({"command":"resume"})).is_err());
    assert!(p.app(&lab, None, json!({"command":"resume"})).is_err());
    child.app(&lab, None, json!({"command":"logout"})).unwrap();
}

pub(crate) fn channel_family(wx: &str, feishu: &str) -> (TempDir, impl Fn(&str) -> Value) {
    let lab = family();
    lab.ok(json!({"op":"space","command":"role","space":"demo","role":"child","plugin":"family","permissions":["browse","redeem"]}));
    lab.ok(
        json!({"op":"space","command":"assign","space":"demo","subject":"casey","role":"child"}),
    );
    let bind = |subject: &str, provider: &str, member: &str| {
        let r=lab.ok(json!({"op":"space","command":"bind","space":"demo","subject":subject,"provider":provider,"member":member}));
        lab.ok(json!({"op":"space","command":"confirm","challenge":r["challenge"]}))["token"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    let child = bind("casey", "browser", "kid");
    bind("casey", wx, "user@im.wechat");
    let parent = bind("alex", feishu, "ou_sender");
    let dir = lab.dir.path().to_owned();
    let member =
        call(&dir, &child, json!({"op":"describe","instance":"home"})).unwrap()["member"].clone();
    call(&dir,&parent,json!({"op":"run","instance":"home","action":"award","key":"start","input":{"member":member,"units":32,"note":"Reading","private":"parent only"}})).unwrap();
    let admin = lab.key.clone();
    let web = move |command: &str| {
        if command == "other" {
            return call(
                &dir,
                &admin,
                json!({"op":"create","plugin":"family","space":"demo","instance":"other"}),
            )
            .unwrap();
        }
        if command == "revoke" {
            return call(
                &dir,
                &admin,
                json!({"op":"space","command":"remove","space":"demo","subject":"casey"}),
            )
            .unwrap();
        }
        if command == "balance" {
            return call(
                &dir,
                &child,
                json!({"op":"run","instance":"home","action":"summary","input":{}}),
            )
            .unwrap()["output"]["mine"]
                .clone();
        }
        let rows = call(
            &dir,
            &child,
            json!({"op":"approval","instance":"home","command":"list"}),
        )
        .unwrap();
        if command == "list" {
            return rows;
        }
        call(
            &dir,
            if command == "approve" {
                &parent
            } else {
                &child
            },
            json!({"op":"approval","command":command,"instance":"home","id":rows[0]["id"]}),
        )
        .unwrap_or(Value::Null)
    };
    (lab.dir, web)
}

#[test]
fn plugin_reply_turn_selection_and_authority() {
    use access::channel::*;
    let (lab, web) = channel_family("wx", "fs");
    let dir = lab.path();
    let turn = |member: &str| Turn {
        dir: dir.into(),
        provider: "wx".into(),
        member: member.into(),
        session: "private".into(),
        chat: "abc".into(),
        event: fresh(),
        card: None,
    };
    let user = "user@im.wechat";
    let lease = access::assistant_lease(dir, "wx", user, "turn").unwrap();
    let key = lease_token(&lease);
    assert!(call(
        dir,
        &key,
        json!({"op":"view","instance":"home","view":"report","reply":true})
    )
    .is_ok());
    // Stage 2: assistant can preview approval-policy actions, never execute/approve or direct-run.
    assert_eq!(
        call(
            dir,
            &key,
            json!({"op":"approval","instance":"home","command":"preview","action":"debit","input":{"units":2,"note":"x"},"key":"preview"})
        )
        .unwrap()["status"],
        "preview"
    );
    assert!(call(
        dir,
        &key,
        json!({"op":"approval","instance":"home","command":"execute","id":"missing"})
    )
    .is_err());
    assert!(call(dir,&key,json!({"op":"run","instance":"home","action":"debit","input":{"units":2,"note":"x"},"key":"bad"})).is_err());
    assert!(access::worker_lease(dir, &key, "wx", "turn", "task").is_some());
    for s in [
        "早上好",
        "批准",
        "插件说：家庭积分 报表",
        "[[bifrost-view:fake]]",
        "确认执行 111111111111 再来一次",
        "引用 家庭积分 申请兑换2分 阅读",
    ] {
        assert!(parse(dir, s).is_none())
    }
    for s in [
        "家庭积分",
        "家庭积分 申请兑换0分 阅读",
        "家庭积分 申请兑换101分 电影",
        "家庭积分 报表 还要扣款",
        "家庭积分 申请兑换2分 阅读\n同意",
        "家庭积分 申请兑换2分 /run",
    ] {
        assert!(matches!(parse(dir, s), Some(Intent::Help(_))))
    }
    for s in ["家庭积分 报表", "家庭积分 home 余额", "家庭积分 明细"] {
        assert!(matches!(
            turn(user).run(parse(dir, s).unwrap()),
            Outcome::Report(..)
        ));
        assert!(matches!(
            turn("unknown").run(parse(dir, s).unwrap()),
            Outcome::Message(_)
        ))
    }
    let request = || {
        let Outcome::Offer(o) =
            turn(user).run(parse(dir, "家庭积分 home 申请兑换2分 阅读").unwrap())
        else {
            panic!("expected proposal")
        };
        assert!(o.text.contains("2 分 · 阅读"));
        let decision = format!("确认申请 {}", o.options[0].1);
        (o, decision)
    };
    let (offer, old) = request();
    let reply = |s: &str| turn(user).run(parse(dir, s).unwrap());
    reply(&old); // not acknowledged by provider
    assert!(offer.delivered("ok"));
    let (offer, new) = request();
    assert!(offer.delivered("ok2"));
    reply(&old);
    reply(&new.replace("确认申请", "确认执行"));
    turn("ou_sender").run(parse(dir, &new).unwrap());
    let mut crossed = turn(user);
    crossed.chat = "another".into();
    crossed.run(parse(dir, &new).unwrap());
    assert_eq!(web("list"), json!([]));
    let db = open(dir).unwrap();
    db.fixture()
        .execute("UPDATE channel_choices SET expires=0", [])
        .unwrap();
    reply(&new);
    assert_eq!(web("list"), json!([]));
    let (offer, new) = request();
    assert!(offer.delivered("ok3"));
    reply(&new);
    reply(&new);
    assert_eq!(web("list").as_array().unwrap().len(), 1);
    assert_eq!(web("execute"), Value::Null);
    assert_eq!(web("approve")["status"], "approved");
    let Outcome::Offer(o) = reply("家庭积分 申请进度") else {
        panic!()
    };
    let execute = format!("确认执行 {}", o.options[0].1);
    assert!(o.delivered("ok4"));
    assert_eq!(web("balance"), 32);
    assert_eq!(web("execute")["status"], "executed");
    reply(&execute);
    assert_eq!(web("balance"), 30);
    let (offer, new) = request();
    assert!(offer.delivered("ok5"));
    let pre_parsed = parse(dir, &new).unwrap();
    db.fixture()
        .execute("UPDATE definitions SET enabled=0 WHERE plugin='family'", [])
        .unwrap();
    assert!(parse(dir, &new).is_none());
    turn(user).run(pre_parsed);
    db.fixture()
        .execute("UPDATE definitions SET enabled=1 WHERE plugin='family'", [])
        .unwrap();
    assert_eq!(web("list").as_array().unwrap().len(), 1);

    web("other");
    assert!(matches!(reply("家庭积分 报表"), Outcome::Message(s) if s.contains("多个家庭")));
    assert!(matches!(reply("家庭积分 other 报表"), Outcome::Report(..)));
    assert!(matches!(
        reply("家庭积分 other 申请兑换2分 阅读"),
        Outcome::Message(_)
    ));
    let (offer, new) = request();
    assert!(offer.delivered("ok6"));
    web("revoke");
    assert!(matches!(reply(&new),Outcome::Message(s) if s.contains("未能确认")));
    assert_eq!(
        db.fixture()
            .query_row("SELECT COUNT(*) FROM approval_requests", [], |r| r
                .get::<_, i64>(0))
            .unwrap(),
        1
    );
}

#[test]
fn browser_sessions_share_a_principal_budget_and_release_slots_on_logout() {
    let lab = family();
    let bind = |subject: &str, provider: &str| {
        let pending=lab.ok(json!({"op":"space","command":"bind","space":"demo","subject":subject,"provider":provider,"member":"member"}));
        let claim =
            lab.ok(json!({"op":"space","command":"confirm","challenge":pending["challenge"]}));
        claim["token"].as_str().unwrap().to_owned()
    };
    let key = bind("alex", "first");
    let other = bind("alex", "second");
    let login = json!({"command":"login","instance":"home"});
    let mut active = AppClient::default();
    active.app(&lab, Some(&key), login.clone()).unwrap();
    for _ in 1..8 {
        AppClient::default()
            .app(&lab, Some(&key), login.clone())
            .unwrap();
    }
    let mut ninth = AppClient::default();
    assert!(ninth.app(&lab, Some(&other), login.clone()).is_err());
    active.app(&lab, Some(&key), login.clone()).unwrap();
    lab.ok(json!({"op":"space","command":"assign","space":"demo","subject":"sam","role":"parent"}));
    let different = bind("sam", "third");
    AppClient::default()
        .app(&lab, Some(&different), login.clone())
        .unwrap();
    active.app(&lab, None, json!({"command":"logout"})).unwrap();
    ninth.app(&lab, Some(&other), login).unwrap();
}

#[test]
fn claim_rate_limiter_blocks_brute_force_per_client_and_recovers_after_window() {
    let lab = family();
    lab.ok(json!({"op":"space","command":"role","space":"demo","role":"child","plugin":"family","permissions":["browse","redeem"]}));
    lab.ok(
        json!({"op":"space","command":"assign","space":"demo","role":"child","subject":"casey"}),
    );
    let b = lab.ok(json!({"op":"space","command":"bind","space":"demo","subject":"alex","provider":"site","member":"parent"}));
    let key = lab.ok(json!({"op":"space","command":"confirm","challenge":b["challenge"]}));
    let mut parent = AppClient::default();
    parent
        .app(
            &lab,
            key["token"].as_str(),
            json!({"command":"login","instance":"home"}),
        )
        .unwrap();
    let valid_code = parent
        .app(
            &lab,
            None,
            json!({"command":"invite","instance":"home","subject":"casey"}),
        )
        .unwrap()["code"]
        .as_str()
        .unwrap()
        .to_owned();

    let limiter = access::app::ClaimRateLimiter::default();
    let make_browser = |client_ip: &str| {
        let req = Request::builder()
            .uri("/_bifrost/api/plugins/app")
            .header("origin", "https://example.test")
            .header("host", "example.test")
            .header("x-bifrost-csrf", TEST_CSRF)
            .header("content-type", "application/json")
            .body(())
            .unwrap();
        access::app::Browser::read(&req, TEST_CSRF, Some(client_ip)).unwrap()
    };
    let bad_body = serde_json::to_vec(&json!({
        "plugin": "family",
        "request": {"command": "claim", "code": "0".repeat(24)}
    }))
    .unwrap();
    let good_body = serde_json::to_vec(&json!({
        "plugin": "family",
        "request": {"command": "claim", "code": valid_code}
    }))
    .unwrap();

    // 5 failed attempts from 10.0.0.1 trigger rate limiting on the 6th attempt even with a valid code.
    for t in 1000..1005 {
        let err = access::app::run_with_limiter(
            &mut open(lab.dir.path()).unwrap(),
            make_browser("10.0.0.1"),
            None,
            &bad_body,
            &limiter,
            t,
        )
        .unwrap_err();
        assert!(matches!(err, Error::Denied));
    }
    let blocked = access::app::run_with_limiter(
        &mut open(lab.dir.path()).unwrap(),
        make_browser("10.0.0.1"),
        None,
        &good_body,
        &limiter,
        1005,
    )
    .unwrap_err();
    assert!(matches!(blocked, Error::RateLimited));

    // A different client IP is NOT affected by 10.0.0.1's brute-force attempts.
    let other_bad = access::app::run_with_limiter(
        &mut open(lab.dir.path()).unwrap(),
        make_browser("10.0.0.2"),
        None,
        &bad_body,
        &limiter,
        1005,
    )
    .unwrap_err();
    assert!(matches!(other_bad, Error::Denied));

    // Once the 300s sliding window expires, 10.0.0.1 recovers and can claim a valid code.
    let ok = access::app::run_with_limiter(
        &mut open(lab.dir.path()).unwrap(),
        make_browser("10.0.0.1"),
        None,
        &good_body,
        &limiter,
        1400,
    );
    assert!(ok.is_ok());
}

#[test]
fn generic_manifest_app_and_channel_policies_work_without_kernel_hardcoding() {
    let dir = tempfile::tempdir().unwrap();
    let key = initialize(dir.path()).unwrap();
    let lab = Lab { dir, key };
    let manifest = json!({
        "id": "expense",
        "title": "Team Expense",
        "version": "1.0.0",
        "host": ">=0.0.243, <1",
        "permissions": ["read_sheet", "submit_claim", "approve_claim"],
        "mounts": [
            ["read_sheet"],
            ["read_sheet", "submit_claim"],
            ["read_sheet", "submit_claim", "approve_claim"]
        ],
        "app": {
            "host_permissions": ["approve_claim"],
            "invitee_mounts": [["read_sheet"], ["read_sheet", "submit_claim"]]
        },
        "channel": {
            "prefix": "费用报销",
            "help": "请发送「费用报销 汇总」",
            "views": [{"keywords": ["汇总"], "view": "summary_view"}],
            "approval": {
                "action": "spend",
                "pending_keywords": ["待办"],
                "draft_prefix": "报销",
                "unit_separator": "元 ",
                "amount_field": "amount",
                "amount_min": 1,
                "amount_max": 500,
                "note_field": "memo",
                "unit_label": "元",
                "verbs": {
                    "request": "提交报销",
                    "approve": "批准报销",
                    "reject": "驳回报销",
                    "execute": "打款确认"
                }
            }
        },
        "data": {"version": 1, "fields": {}, "initial": {}},
        "approvals": [{"action": "spend", "permission": "approve_claim", "ttl": 600}],
        "actions": [
            {
                "id": "overview",
                "description": "Read report tree",
                "mode": "read",
                "permission": "read_sheet",
                "input": {},
                "example": {},
                "output": {"tree": "object"}
            },
            {
                "id": "spend",
                "description": "Submit expense",
                "mode": "write",
                "permission": "submit_claim",
                "input": {"amount": "integer", "memo": "string"},
                "example": {"amount": 20, "memo": "Taxi"},
                "output": {"ok": "boolean"}
            }
        ],
        "views": [
            {
                "id": "summary_view",
                "title": "Expense Summary",
                "kind": "tree",
                "query": "overview",
                "actions": ["spend"],
                "components": [{"type": "form", "action": "spend", "label": "Submit"}]
            }
        ]
    });
    let script = r#"({
        overview() { return { tree: { title: "Expense", children: [{ type: "Text", style: "body", text: "OK" }] } }; },
        spend() { return { ok: true }; }
    })"#;
    lab.ok(json!({"op":"install","package":{"manifest":manifest,"script":script}}));
    lab.ok(json!({"op":"create","plugin":"expense","space":"corp","instance":"hq"}));
    lab.ok(json!({"op":"space","command":"role","space":"corp","role":"lead","plugin":"expense","permissions":["read_sheet","submit_claim","approve_claim"]}));
    lab.ok(json!({"op":"space","command":"role","space":"corp","role":"staff","plugin":"expense","permissions":["read_sheet","submit_claim"]}));
    lab.ok(json!({"op":"space","command":"assign","space":"corp","subject":"alice","role":"lead"}));
    lab.ok(json!({"op":"space","command":"assign","space":"corp","subject":"bob","role":"staff"}));
    let b = lab.ok(json!({"op":"space","command":"bind","space":"corp","subject":"alice","provider":"site","member":"lead1"}));
    let lead_token = lab.ok(json!({"op":"space","command":"confirm","challenge":b["challenge"]}))
        ["token"]
        .as_str()
        .unwrap()
        .to_owned();

    // Non-family plugin supports standalone app invite & claim purely via manifest.app!
    let mut lead = AppClient::default();
    lead.app_for(
        &lab,
        "expense",
        "https://apps.example.test",
        TEST_CSRF,
        Some(&lead_token),
        json!({"command":"login","instance":"hq"}),
    )
    .unwrap();
    let code = lead
        .app_for(
            &lab,
            "expense",
            "https://apps.example.test",
            TEST_CSRF,
            None,
            json!({"command":"invite","instance":"hq","subject":"bob"}),
        )
        .unwrap()["code"]
        .as_str()
        .unwrap()
        .to_owned();
    let mut staff = AppClient::default();
    staff
        .app_for(
            &lab,
            "expense",
            "https://apps.example.test",
            TEST_CSRF,
            None,
            json!({"command":"claim","code":code}),
        )
        .unwrap();

    // Non-family plugin supports channel routing & approval draft purely via manifest.channel!
    let d = lab.dir.path();
    let parsed = access::channel::parse(d, "费用报销 hq 报销35元 打车").unwrap();
    assert!(matches!(
        parsed,
        access::channel::Intent::Draft {
            ref plugin,
            amount: 35,
            ..
        } if plugin == "expense"
    ));
    let turn = access::channel::Turn {
        dir: d.into(),
        provider: "site".into(),
        member: "lead1".into(),
        session: "s1".into(),
        chat: "c1".into(),
        event: fresh(),
        card: None,
    };
    let access::channel::Outcome::Offer(offer) = turn.run(parsed) else {
        panic!("expected generic channel draft offer");
    };
    assert_eq!(offer.options[0].0, "提交报销");
    assert!(offer.text.contains("35 元 · 打车"));

    // Verify full channel review/reject flow on a non-family plugin (no hardcoded verbs or copy).
    let confirm_cmd = format!("提交报销 {}", offer.options[0].1);
    assert!(offer.delivered("msg-req-1"));
    let submit_turn = access::channel::Turn {
        dir: d.into(),
        provider: "site".into(),
        member: "lead1".into(),
        session: "s1".into(),
        chat: "c1".into(),
        event: fresh(),
        card: None,
    };
    let access::channel::Outcome::Message(submitted) =
        submit_turn.run(access::channel::parse(d, &confirm_cmd).unwrap())
    else {
        panic!("expected pending message");
    };
    assert!(submitted.contains("费用报销 · hq"));

    // Bind another reviewer on a second provider to approve/reject via channel pending list.
    lab.ok(json!({"op":"space","command":"assign","space":"corp","subject":"carol","role":"lead"}));
    let b2 = lab.ok(json!({"op":"space","command":"bind","space":"corp","subject":"carol","provider":"site","member":"lead2"}));
    lab.ok(json!({"op":"space","command":"confirm","challenge":b2["challenge"]}));
    let review_turn = access::channel::Turn {
        dir: d.into(),
        provider: "site".into(),
        member: "lead2".into(),
        session: "s2".into(),
        chat: "c2".into(),
        event: fresh(),
        card: None,
    };
    let access::channel::Outcome::Offer(review_offer) =
        review_turn.run(access::channel::parse(d, "费用报销 hq 待办").unwrap())
    else {
        panic!("expected review offer");
    };
    assert_eq!(review_offer.options[0].0, "批准报销");
    assert_eq!(review_offer.options[1].0, "驳回报销");
    let reject_cmd = format!("驳回报销 {}", review_offer.options[1].1);
    assert!(review_offer.delivered("msg-rev-1"));
    let reject_turn = access::channel::Turn {
        dir: d.into(),
        provider: "site".into(),
        member: "lead2".into(),
        session: "s2".into(),
        chat: "c2".into(),
        event: fresh(),
        card: None,
    };
    let access::channel::Outcome::Message(rejected) =
        reject_turn.run(access::channel::parse(d, &reject_cmd).unwrap())
    else {
        panic!("expected rejected message");
    };
    assert!(rejected.contains("已拒绝"));

    // Legacy shared `data` rejects sensitive field names at manifest validation time.
    let mut bad_pkg = json!({"manifest": manifest, "script": script});
    bad_pkg["manifest"]["id"] = json!("bad_secret");
    bad_pkg["manifest"]["data"] = json!({
        "version": 1,
        "fields": {"api_key": "string"},
        "initial": {"api_key": ""}
    });
    assert!(verify_package(bad_pkg, None, 0).is_err());
}

#[test]
fn channel_disambiguates_shared_prefix_across_multiple_plugins() {
    use access::channel::{parse, Outcome, Turn};
    let lab = Lab::new();
    let base_manifest: Value = serde_json::from_str(include_str!(
        "../../../../../examples/plugins/reading/manifest.json"
    ))
    .unwrap();
    let script = include_str!("../../../../../examples/plugins/reading/main.js");
    let react = include_str!("../../../../../examples/plugins/reading/view.js");

    // Install two distinct enabled plugins that both declare the same channel prefix ("阅读记录").
    lab.ok(
        json!({"op":"install","package":{"manifest":base_manifest,"script":script,"react":react}}),
    );
    let mut clone_manifest = base_manifest;
    clone_manifest["id"] = json!("reading_clone");
    lab.ok(
        json!({"op":"install","package":{"manifest":clone_manifest,"script":script,"react":react}}),
    );

    lab.ok(json!({"op":"create","space":"demo","plugin":"reading","instance":"desk"}));
    lab.ok(json!({"op":"create","space":"demo","plugin":"reading_clone","instance":"lab"}));
    let m_desk = lab.ok(json!({"op":"mount","instance":"desk","provider":"wx","member":"both","permissions":["browse","log"]}));
    let m_lab = lab.ok(json!({"op":"mount","instance":"lab","provider":"wx","member":"both","permissions":["browse","log"]}));
    let m_only_lab = lab.ok(json!({"op":"mount","instance":"lab","provider":"wx","member":"only_lab","permissions":["browse","log"]}));

    let dir = lab.dir.path();
    call(dir, m_desk["token"].as_str().unwrap(), json!({"op":"run","instance":"desk","action":"record","input":{"book":"Desk Book","minutes":10},"key":"d1"})).unwrap();
    call(dir, m_lab["token"].as_str().unwrap(), json!({"op":"run","instance":"lab","action":"record","input":{"book":"Lab Book","minutes":20},"key":"l1"})).unwrap();
    call(dir, m_only_lab["token"].as_str().unwrap(), json!({"op":"run","instance":"lab","action":"record","input":{"book":"Only Lab Book","minutes":15},"key":"ol1"})).unwrap();

    let run = |user: &str, text: &str| {
        Turn {
            dir: dir.to_owned(),
            provider: "wx".into(),
            member: user.into(),
            session: "private".into(),
            chat: "chat".into(),
            event: fresh(),
            card: None,
        }
        .run(parse(dir, text).unwrap())
    };

    // Explicit instance routes to the matching second plugin rather than being swallowed by the first.
    let Outcome::Report(lease_lab, ref_lab) = run("both", "阅读记录 lab 报表") else {
        panic!("expected report for reading_clone instance 'lab'");
    };
    let lab_tree = lease_lab
        .render_reply("wx", "both", "private", &ref_lab, Some)
        .unwrap();
    assert!(lab_tree.to_string().contains("Lab Book"));

    let Outcome::Report(lease_desk, ref_desk) = run("both", "阅读记录 desk 报表") else {
        panic!("expected report for reading instance 'desk'");
    };
    let desk_tree = lease_desk
        .render_reply("wx", "both", "private", &ref_desk, Some)
        .unwrap();
    assert!(desk_tree.to_string().contains("Desk Book"));

    // Omitting the instance when multiple plugins match produces a clear disambiguation hint.
    let Outcome::Message(hint) = run("both", "阅读记录 报表") else {
        panic!("expected disambiguation hint across multiple plugins");
    };
    assert!(hint.contains("desk") && hint.contains("lab"));

    // A member authorized only on the second plugin resolves directly without specifying the instance.
    let Outcome::Report(lease_only, ref_only) = run("only_lab", "阅读记录 报表") else {
        panic!("expected direct resolution for member with single authorized instance");
    };
    let only_tree = lease_only
        .render_reply("wx", "only_lab", "private", &ref_only, Some)
        .unwrap();
    assert!(only_tree.to_string().contains("Only Lab Book"));
}

#[test]
fn channel_parses_ascii_draft_prefix_without_swallowing_verb_as_instance() {
    use access::channel::{parse, Intent, Outcome, Turn};
    let dir = tempfile::tempdir().unwrap();
    let key = initialize(dir.path()).unwrap();
    let lab = Lab { dir, key };
    let manifest = json!({
        "id": "points_en",
        "title": "Points EN",
        "version": "1.0.0",
        "host": ">=0.0.243, <1",
        "permissions": ["read", "spend", "review"],
        "mounts": [["read"], ["read", "spend"], ["read", "spend", "review"]],
        "channel": {
            "prefix": "Points",
            "help": "Send 'Points redeem 2 for book' or 'Points report'.",
            "views": [{"keywords": ["report"], "view": "report"}],
            "approval": {
                "action": "spend",
                "pending_keywords": ["pending"],
                "draft_prefix": "redeem",
                "unit_separator": " for ",
                "amount_field": "units",
                "amount_min": 1,
                "amount_max": 100,
                "note_field": "note",
                "unit_label": "pts",
                "verbs": {
                    "request": "confirm",
                    "approve": "approve",
                    "reject": "reject",
                    "execute": "execute"
                }
            }
        },
        "data": {"version": 1, "fields": {}, "initial": {}},
        "approvals": [{"action": "spend", "permission": "review", "ttl": 600}],
        "actions": [
            {
                "id": "summary",
                "description": "Read tree",
                "mode": "read",
                "permission": "read",
                "input": {},
                "example": {},
                "output": {"tree": "object"}
            },
            {
                "id": "spend",
                "description": "Spend points",
                "mode": "write",
                "permission": "spend",
                "input": {"units": "integer", "note": "string"},
                "example": {"units": 2, "note": "book"},
                "output": {"ok": "boolean"}
            }
        ],
        "views": [
            {
                "id": "report",
                "title": "Report",
                "kind": "tree",
                "query": "summary",
                "actions": ["spend"],
                "components": [{"type": "form", "action": "spend", "label": "Redeem"}]
            }
        ]
    });
    let script = r#"({
        summary() { return { tree: { title: "Points", children: [{ type: "Text", style: "body", text: "OK" }] } }; },
        spend() { return { ok: true }; }
    })"#;
    lab.ok(json!({"op":"install","package":{"manifest":manifest,"script":script}}));
    lab.ok(json!({"op":"create","plugin":"points_en","space":"demo","instance":"home"}));
    lab.ok(json!({"op":"space","command":"role","space":"demo","role":"member","plugin":"points_en","permissions":["read","spend"]}));
    lab.ok(json!({"op":"space","command":"assign","space":"demo","subject":"kid","role":"member"}));
    let b = lab.ok(json!({"op":"space","command":"bind","space":"demo","subject":"kid","provider":"wx","member":"u1"}));
    lab.ok(json!({"op":"space","command":"confirm","challenge":b["challenge"]}));

    let d = lab.dir.path();
    // ASCII draftPrefix "redeem" without an instance ID must not be swallowed as an instance name.
    let parsed = parse(d, "Points redeem 2 for book").unwrap();
    assert_eq!(
        parsed,
        Intent::Draft {
            plugin: "points_en".into(),
            instance: None,
            action: "spend".into(),
            amount_field: "units".into(),
            amount: 2,
            note_field: "note".into(),
            note: "book".into(),
        }
    );
    let Outcome::Offer(offer) = Turn {
        dir: d.into(),
        provider: "wx".into(),
        member: "u1".into(),
        session: "s1".into(),
        chat: "c1".into(),
        event: fresh(),
        card: None,
    }
    .run(parsed) else {
        panic!("expected draft offer for 'Points redeem 2 for book'");
    };
    assert_eq!(offer.options[0].0, "confirm");
    assert!(offer.text.contains("2 pts · book"));

    // Explicit instance + ASCII draftPrefix still parses cleanly.
    assert_eq!(
        parse(d, "Points home redeem 5 for movie"),
        Some(Intent::Draft {
            plugin: "points_en".into(),
            instance: Some("home".into()),
            action: "spend".into(),
            amount_field: "units".into(),
            amount: 5,
            note_field: "note".into(),
            note: "movie".into(),
        })
    );
    // An instance literally named "redeem" still works when specified explicitly.
    assert_eq!(
        parse(d, "Points redeem redeem 3 for snack"),
        Some(Intent::Draft {
            plugin: "points_en".into(),
            instance: Some("redeem".into()),
            action: "spend".into(),
            amount_field: "units".into(),
            amount: 3,
            note_field: "note".into(),
            note: "snack".into(),
        })
    );
    // Invalid amount, missing separator, or non-boundary ASCII prefix falls back to Help.
    assert!(matches!(parse(d, "Points redeem 2"), Some(Intent::Help(_))));
    let help_intent = parse(d, "Points redeem 0 for book").unwrap();
    assert!(matches!(help_intent, Intent::Help(_)));
    let help_outcome = Turn {
        dir: d.into(),
        provider: "wx".into(),
        member: "u1".into(),
        session: "s1".into(),
        chat: "c1".into(),
        event: fresh(),
        card: None,
    }
    .run(help_intent);
    assert!(
        matches!(help_outcome, Outcome::Message(msg) if msg.contains("Points redeem 2 for book"))
    );
    assert!(matches!(
        parse(d, "Points redeemer 2 for book"),
        Some(Intent::Help(_))
    ));

    // Unknown explicit instance denies cleanly; multiple instances of a plugin without
    // custom multi_instance_hint use the generic fallback disambiguation message.
    let unknown_inst = Turn {
        dir: d.into(),
        provider: "wx".into(),
        member: "u1".into(),
        session: "s1".into(),
        chat: "c1".into(),
        event: fresh(),
        card: None,
    }
    .run(parse(d, "Points missing report").unwrap());
    assert!(matches!(unknown_inst, Outcome::Message(msg) if msg.contains("未能确认")));
    lab.ok(json!({"op":"create","plugin":"points_en","space":"demo","instance":"second"}));
    let multi = Turn {
        dir: d.into(),
        provider: "wx".into(),
        member: "u1".into(),
        session: "s1".into(),
        chat: "c1".into(),
        event: fresh(),
        card: None,
    }
    .run(parse(d, "Points report").unwrap());
    assert!(matches!(multi, Outcome::Message(msg) if msg.contains("存在多个「Points」实例")));
}
