use super::*;

fn leased(lease: &access::Lease) -> String {
    let mut env = std::collections::BTreeMap::new();
    lease.attach(&mut env, None);
    env.remove("BIFROST_PLUGIN_AGENT_TOKEN").unwrap()
}

fn tiered_package() -> Value {
    let manifest = json!({
        "id": "tiered",
        "title": "Tiered Notes",
        "version": "1.0.0",
        "host": ">=0.0.243, <1",
        "permissions": ["read", "write_own", "review"],
        "mounts": [
            ["read"],
            ["read", "write_own"],
            ["read", "review"],
            ["read", "write_own", "review"]
        ],
        "data": {
            "version": 1,
            "fields": {
                "banner": "string",
                "transfers": "integer"
            },
            "initial": {
                "banner": "initial",
                "transfers": 0
            }
        },
        "collections": {
            "notes": {
                "fields": {
                    "owner": "string",
                    "title": "string",
                    "body": "string"
                },
                "indexes": ["owner"],
                "policy": {
                    "owner": "owner",
                    "rules": [
                        {
                            "permission": "read",
                            "scope": "own",
                            "read": ["owner", "title", "body"]
                        },
                        {
                            "permission": "write_own",
                            "scope": "own",
                            "write": ["title", "body"],
                            "remove": true
                        }
                    ]
                }
            }
        },
        "approvals": [
            {
                "action": "transfer_quota",
                "permission": "review",
                "ttl": 600
            }
        ],
        "actions": [
            {
                "id": "list_notes",
                "description": "Read own notes and current banner",
                "mode": "read",
                "permission": "read",
                "input": {},
                "example": {},
                "output": {
                    "banner": "string",
                    "transfers": "integer",
                    "notes": "array"
                }
            },
            {
                "id": "add_note",
                "description": "Create or update own note directly",
                "mode": "write",
                "write_policy": "auto",
                "permission": "write_own",
                "input": {
                    "id": "string",
                    "title": "string",
                    "body": "string",
                    "target": "string"
                },
                "example": {
                    "id": "n1",
                    "title": "Hello",
                    "body": "World",
                    "target": ""
                },
                "output": {
                    "saved": "string"
                }
            },
            {
                "id": "publish_banner",
                "description": "Update shared banner with explicit user confirmation",
                "mode": "write",
                "write_policy": "confirm",
                "permission": "write_own",
                "input": {
                    "banner": "string"
                },
                "example": {
                    "banner": "Welcome"
                },
                "output": {
                    "banner": "string"
                }
            },
            {
                "id": "transfer_quota",
                "description": "Transfer quota requiring independent approval",
                "mode": "write",
                "write_policy": "approval",
                "permission": "write_own",
                "input": {
                    "amount": "integer"
                },
                "example": {
                    "amount": 5
                },
                "output": {
                    "transfers": "integer"
                }
            }
        ],
        "views": [
            {
                "id": "main",
                "title": "Notes",
                "kind": "declarative",
                "query": "list_notes",
                "actions": ["add_note", "publish_banner", "transfer_quota"],
                "components": [
                    {"type": "statistic", "label": "Banner", "field": "banner"}
                ]
            }
        ]
    });
    let script = r#"({
        list_notes(_input, host) {
            const state = host.get();
            const rows = host.db.query("notes", { limit: 50 }).rows;
            return {
                banner: state.banner,
                transfers: state.transfers,
                notes: rows
            };
        },
        add_note(input, host) {
            const existing = host.db.get("notes", input.id);
            const row = { title: input.title, body: input.body };
            if (input.target && input.target.length > 0) {
                row.owner = input.target;
            }
            if (existing) {
                host.db.update("notes", input.id, row);
            } else {
                host.db.insert("notes", input.id, row);
            }
            return { saved: input.id };
        },
        publish_banner(input, host) {
            if (!input.banner || input.banner.trim().length === 0) {
                throw new Error("banner required");
            }
            const state = host.get();
            host.set({ ...state, banner: input.banner });
            return { banner: input.banner };
        },
        transfer_quota(input, host) {
            if (input.amount <= 0) {
                throw new Error("positive amount required");
            }
            const state = host.get();
            const next = state.transfers + input.amount;
            host.set({ ...state, transfers: next });
            return { transfers: next };
        }
    })"#;
    let skills = json!({
        "skills/SKILL.md": "---\nname: tiered-read\ndescription: Read notes and banner.\nactions: [list_notes]\n---\n# Read\nUse list_notes.\n",
        "skills/auto/SKILL.md": "---\nname: tiered-auto\ndescription: Auto write own note.\nactions: [list_notes, add_note]\n---\n# Auto\nUse add_note directly.\n",
        "skills/confirm/SKILL.md": "---\nname: tiered-confirm\ndescription: Confirm banner update.\nactions: [publish_banner]\n---\n# Confirm\nUse proposal create.\n",
        "skills/approval/SKILL.md": "---\nname: tiered-approval\ndescription: Request quota transfer approval.\nactions: [transfer_quota]\n---\n# Approval\nUse approval request.\n"
    });
    json!({
        "op": "install",
        "package": {
            "manifest": manifest,
            "script": script,
            "skills": skills
        }
    })
}

fn setup_tiered_lab() -> (Lab, String, String, String, String) {
    let dir = tempfile::tempdir().unwrap();
    let key = initialize(dir.path()).unwrap();
    let lab = Lab { dir, key };
    lab.ok(tiered_package());
    lab.ok(json!({"op":"create","plugin":"tiered","space":"demo","instance":"desk"}));

    // Roles: member (read + write_own), viewer (read), reviewer (read + review)
    lab.ok(json!({"op":"space","command":"role","space":"demo","role":"member","plugin":"tiered","permissions":["read","write_own"]}));
    lab.ok(json!({"op":"space","command":"role","space":"demo","role":"viewer","plugin":"tiered","permissions":["read"]}));
    lab.ok(json!({"op":"space","command":"role","space":"demo","role":"reviewer","plugin":"tiered","permissions":["read","review"]}));

    lab.ok(
        json!({"op":"space","command":"assign","space":"demo","subject":"alex","role":"member"}),
    );
    lab.ok(json!({"op":"space","command":"assign","space":"demo","subject":"bea","role":"member"}));
    lab.ok(json!({"op":"space","command":"assign","space":"demo","subject":"sam","role":"viewer"}));
    lab.ok(
        json!({"op":"space","command":"assign","space":"demo","subject":"rev","role":"reviewer"}),
    );

    let bind_confirm = |subject: &str, provider: &str, member: &str| -> String {
        let preview = lab.ok(json!({
            "op":"space","command":"bind","space":"demo",
            "subject":subject,"provider":provider,"member":member
        }));
        lab.ok(json!({"op":"space","command":"confirm","challenge":preview["challenge"]}))["token"]
            .as_str()
            .unwrap()
            .to_owned()
    };

    let alex = bind_confirm("alex", "fs", "ou_alex");
    let bea = bind_confirm("bea", "fs", "ou_bea");
    let sam = bind_confirm("sam", "fs", "ou_sam");
    let rev = bind_confirm("rev", "fs", "ou_rev");
    (lab, alex, bea, sam, rev)
}

#[test]
fn write_policy_manifest_validation_and_upgrade_relaxation_guard() {
    let dir = tempfile::tempdir().unwrap();
    let key = initialize(dir.path()).unwrap();
    let lab = Lab { dir, key };

    // 1. write_policy on Mode::Read is rejected.
    let mut bad_read = tiered_package();
    bad_read["package"]["manifest"]["actions"][0]["write_policy"] = json!("auto");
    lab.reject(bad_read);

    // 2. write_policy: "approval" without matching approvals rule is rejected.
    let mut bad_approval = tiered_package();
    bad_approval["package"]["manifest"]["actions"][2]["write_policy"] = json!("approval");
    lab.reject(bad_approval);

    // 3. write_policy: "auto" or "confirm" on an approval-ruled action is rejected.
    for policy in ["auto", "confirm"] {
        let mut conflicting = tiered_package();
        conflicting["package"]["manifest"]["actions"][3]["write_policy"] = json!(policy);
        lab.reject(conflicting);
    }

    // 4. Valid 1.0.0 install succeeds; legacy Studio (no write_policy) defaults safely to confirm.
    lab.ok(tiered_package());
    lab.ok(json!({"op":"create","plugin":"tiered","space":"demo","instance":"desk"}));
    let digest = lab.ok(json!({"op":"history","plugin":"tiered"}))["digest"]
        .as_str()
        .unwrap()
        .to_owned();

    // 5. Relaxing confirm -> auto on publish_banner is treated as privilege expansion
    //    and requires explicit confirm_permissions: true.
    let mut relaxed = tiered_package();
    relaxed["package"]["manifest"]["version"] = json!("1.1.0");
    relaxed["package"]["manifest"]["actions"][2]["write_policy"] = json!("auto");
    relaxed["replace_digest"] = json!(digest);
    lab.reject(relaxed.clone());

    relaxed["confirm_permissions"] = json!(true);
    lab.ok(relaxed);

    // 6. Tightening auto -> confirm does NOT require confirm_permissions.
    let digest2 = lab.ok(json!({"op":"history","plugin":"tiered"}))["digest"]
        .as_str()
        .unwrap()
        .to_owned();
    let mut tightened = tiered_package();
    tightened["package"]["manifest"]["version"] = json!("1.2.0");
    tightened["package"]["manifest"]["actions"][1]["write_policy"] = json!("confirm");
    tightened["package"]["manifest"]["actions"][2]["write_policy"] = json!("confirm");
    tightened["replace_digest"] = json!(digest2);
    lab.ok(tightened);
}

#[test]
fn three_tier_write_policy_execution_row_isolation_and_skills_catalog() {
    let (lab, alex, bea, _sam, rev) = setup_tiered_lab();
    let dir = lab.dir.path();

    let alex_assistant = access::assistant_lease(dir, "fs", "ou_alex", "s-alex").unwrap();
    let alex_asst_tok = leased(&alex_assistant);
    let alex_worker = access::worker_lease(dir, &alex_asst_tok, "fs", "s-alex", "task-1").unwrap();
    let alex_worker_tok = leased(&alex_worker);
    let sam_assistant = access::assistant_lease(dir, "fs", "ou_sam", "s-sam").unwrap();
    let sam_asst_tok = leased(&sam_assistant);

    // 1. Skills catalog & describe_action_access accurately differentiate all 3 tiers.
    let prompt = alex_assistant.skills_catalog_prompt().unwrap();
    assert!(prompt.contains("list_notes(read,direct)"));
    assert!(prompt.contains("add_note(write,auto:direct)"));
    assert!(prompt.contains("publish_banner(write,confirm:propose)"));
    assert!(prompt.contains("transfer_quota(write,approval:request)"));

    // Viewer (sam) without write_own cannot see any write skill.
    let sam_prompt = sam_assistant.skills_catalog_prompt().unwrap();
    assert!(sam_prompt.contains("list_notes(read,direct)"));
    assert!(!sam_prompt.contains("add_note"));
    assert!(!sam_prompt.contains("publish_banner"));
    assert!(!sam_prompt.contains("transfer_quota"));

    for tok in [&alex_asst_tok, &alex_worker_tok] {
        let skills = call(dir, tok, json!({"op":"skills","instance":"desk"})).unwrap();
        let list = skills["skills"].as_array().unwrap();
        let find_detail = |skill_name: &str, action_id: &str| {
            list.iter().find(|s| s["name"] == skill_name).unwrap()["action_details"]
                .as_array()
                .unwrap()
                .iter()
                .find(|a| a["id"] == action_id)
                .unwrap()
                .clone()
        };
        assert_eq!(
            find_detail("tiered-auto", "add_note"),
            json!({"id":"add_note","mode":"write","write_policy":"auto","execution_mode":"auto","executable":true})
        );
        assert_eq!(
            find_detail("tiered-confirm", "publish_banner"),
            json!({"id":"publish_banner","mode":"write","write_policy":"confirm","execution_mode":"confirm","executable":false})
        );
        assert_eq!(
            find_detail("tiered-approval", "transfer_quota"),
            json!({"id":"transfer_quota","mode":"write","write_policy":"approval","execution_mode":"approval","executable":false})
        );
    }

    // 2. Auto tier: assistant & worker can directly execute write_policy=auto on own rows,
    //    audit is recorded, and cross-member row mutation is strictly blocked by row policy!
    let bea_member_id = call(dir, &bea, json!({"op":"describe","instance":"desk"})).unwrap()
        ["member"]
        .as_str()
        .unwrap()
        .to_owned();
    // Bea creates her own note first.
    call(
        dir,
        &bea,
        json!({"op":"run","instance":"desk","action":"add_note","key":"bea-1",
               "input":{"id":"bea_note","title":"Bea Private","body":"secret","target":""}}),
    )
    .unwrap();

    // Alex's assistant executes auto write for alex's own note -> succeeds!
    let res_asst = call(
        dir,
        &alex_asst_tok,
        json!({"op":"run","instance":"desk","action":"add_note","key":"asst-1",
               "input":{"id":"alex_note_1","title":"From Asst","body":"ok","target":""}}),
    )
    .unwrap();
    assert_eq!(res_asst["output"]["saved"], "alex_note_1");

    // Alex's worker executes auto write for alex's own note -> succeeds!
    let res_worker = call(
        dir,
        &alex_worker_tok,
        json!({"op":"run","instance":"desk","action":"add_note","key":"worker-1",
               "input":{"id":"alex_note_2","title":"From Worker","body":"ok","target":""}}),
    )
    .unwrap();
    assert_eq!(res_worker["output"]["saved"], "alex_note_2");

    // Cross-member row attack: Alex's assistant tries to insert a note owned by Bea -> DENIED!
    assert!(call(
        dir,
        &alex_asst_tok,
        json!({"op":"run","instance":"desk","action":"add_note","key":"spoof-insert",
               "input":{"id":"spoof_bea","title":"Hack","body":"x","target":bea_member_id}})
    )
    .is_err());
    // Cross-member update attack: Alex's worker tries to overwrite Bea's existing note -> DENIED!
    assert!(call(
        dir,
        &alex_worker_tok,
        json!({"op":"run","instance":"desk","action":"add_note","key":"spoof-update",
               "input":{"id":"bea_note","title":"Hacked","body":"x","target":""}})
    )
    .is_err());
    // Viewer (sam) without write_own permission is denied even on auto action!
    assert!(matches!(
        call(
            dir,
            &sam_asst_tok,
            json!({"op":"run","instance":"desk","action":"add_note","key":"sam-denied",
                   "input":{"id":"sam_note","title":"No","body":"no","target":""}})
        ),
        Err(Error::Denied)
    ));
    // Verify Bea's private note is completely untouched and Alex only sees Alex's 2 notes.
    let bea_notes = call(
        dir,
        &bea,
        json!({"op":"run","instance":"desk","action":"list_notes","input":{}}),
    )
    .unwrap();
    assert_eq!(bea_notes["output"]["notes"].as_array().unwrap().len(), 1);
    assert_eq!(
        bea_notes["output"]["notes"][0]["data"]["title"],
        "Bea Private"
    );
    let alex_notes = call(
        dir,
        &alex,
        json!({"op":"run","instance":"desk","action":"list_notes","input":{}}),
    )
    .unwrap();
    assert_eq!(alex_notes["output"]["notes"].as_array().unwrap().len(), 2);

    // Audit log recorded the auto writes.
    let audit_log = lab.ok(json!({"op":"audit"})).to_string();
    assert!(audit_log.contains("add_note") && audit_log.contains("\"ok\""));

    // 3. Confirm tier: direct run is denied for assistant & worker; proposal -> human confirm persists!
    for tok in [&alex_asst_tok, &alex_worker_tok] {
        assert!(matches!(
            call(
                dir,
                tok,
                json!({"op":"run","instance":"desk","action":"publish_banner","key":"direct-no",
                       "input":{"banner":"Hijacked"}})
            ),
            Err(Error::Denied)
        ));
    }
    let proposal = call(
        dir,
        &alex_asst_tok,
        json!({
            "op":"proposal","command":"create","instance":"desk","action":"publish_banner",
            "input":{"banner":"Hello Stage 2"},"summary":"Update banner as requested"
        }),
    )
    .unwrap();
    assert_eq!(proposal["status"], "pending");
    let confirm_token = proposal["confirm_token"].as_str().unwrap().to_owned();
    let confirm_ref = proposal["confirm_ref"].as_str().unwrap().to_owned();
    assert!(confirm_ref.starts_with("[[bifrost-confirm:"));
    assert!(proposal["summary"]
        .as_str()
        .unwrap()
        .contains("Hello Stage 2"));

    // Banner has NOT changed yet!
    assert_eq!(
        call(
            dir,
            &alex,
            json!({"op":"run","instance":"desk","action":"list_notes","input":{}})
        )
        .unwrap()["output"]["banner"],
        "initial"
    );

    // Neither assistant nor worker can self-confirm or cancel!
    for tok in [&alex_asst_tok, &alex_worker_tok] {
        assert!(matches!(
            call(
                dir,
                tok,
                json!({"op":"proposal","command":"confirm","token":confirm_token})
            ),
            Err(Error::Denied)
        ));
        assert!(matches!(
            call(
                dir,
                tok,
                json!({"op":"proposal","command":"cancel","token":confirm_token})
            ),
            Err(Error::Denied)
        ));
    }

    // Human Alex confirms -> host directly runs plugin action and persists!
    let confirmed = call(
        dir,
        &alex,
        json!({"op":"proposal","command":"confirm","token":confirm_token}),
    )
    .unwrap();
    assert_eq!(confirmed["status"], "executed");
    assert_eq!(confirmed["receipt"]["output"]["banner"], "Hello Stage 2");
    assert_eq!(
        call(
            dir,
            &alex,
            json!({"op":"run","instance":"desk","action":"list_notes","input":{}})
        )
        .unwrap()["output"]["banner"],
        "Hello Stage 2"
    );

    // 4. Approval tier: cannot direct-run, cannot bypass via proposal;
    //    assistant/worker CAN request approval -> reviewer approves -> human Alex executes!
    assert!(matches!(
        call(
            dir,
            &alex_asst_tok,
            json!({"op":"run","instance":"desk","action":"transfer_quota","key":"no-direct",
                   "input":{"amount":10}})
        ),
        Err(Error::Denied)
    ));
    assert!(call(
        dir,
        &alex_asst_tok,
        json!({"op":"proposal","command":"create","instance":"desk","action":"transfer_quota",
               "input":{"amount":10}})
    )
    .is_err());

    let ticket = call(
        dir,
        &alex_worker_tok,
        json!({"op":"approval","command":"request","instance":"desk","action":"transfer_quota",
               "key":"req-1","input":{"amount":10}}),
    )
    .unwrap();
    assert_eq!(ticket["status"], "pending");
    assert_eq!(ticket["can_review"], false);
    assert_eq!(ticket["can_execute"], false);
    // Transfers still 0!
    assert_eq!(
        call(
            dir,
            &alex,
            json!({"op":"run","instance":"desk","action":"list_notes","input":{}})
        )
        .unwrap()["output"]["transfers"],
        0
    );
    // Agent cannot approve or execute!
    assert!(matches!(
        call(
            dir,
            &alex_asst_tok,
            json!({"op":"approval","command":"approve","instance":"desk","id":ticket["id"]})
        ),
        Err(Error::Denied)
    ));
    // Reviewer approves -> agent STILL cannot execute -> human Alex executes -> succeeds!
    let approved = call(
        dir,
        &rev,
        json!({"op":"approval","command":"approve","instance":"desk","id":ticket["id"]}),
    )
    .unwrap();
    assert_eq!(approved["status"], "approved");
    assert!(matches!(
        call(
            dir,
            &alex_asst_tok,
            json!({"op":"approval","command":"execute","instance":"desk","id":ticket["id"]})
        ),
        Err(Error::Denied)
    ));
    let executed = call(
        dir,
        &alex,
        json!({"op":"approval","command":"execute","instance":"desk","id":ticket["id"]}),
    )
    .unwrap();
    assert_eq!(executed["status"], "executed");
    assert_eq!(executed["output"]["transfers"], 10);
    assert_eq!(
        call(
            dir,
            &alex,
            json!({"op":"run","instance":"desk","action":"list_notes","input":{}})
        )
        .unwrap()["output"]["transfers"],
        10
    );
}

#[test]
fn proposal_state_machine_blocks_replay_expiry_tampering_cross_user_and_drift() {
    let (lab, alex, bea, _sam, _rev) = setup_tiered_lab();
    let dir = lab.dir.path();
    let alex_assistant = access::assistant_lease(dir, "fs", "ou_alex", "s-alex").unwrap();
    let alex_asst_tok = leased(&alex_assistant);

    let make_proposal = |banner: &str| {
        call(
            dir,
            &alex_asst_tok,
            json!({
                "op":"proposal","command":"create","instance":"desk","action":"publish_banner",
                "input":{"banner":banner}
            }),
        )
        .unwrap()
    };

    // 1. Cross-user confirmation/cancellation blocked (even with valid token/code, even by owner!).
    let p1 = make_proposal("B1");
    let tok1 = p1["confirm_token"].as_str().unwrap();
    let code1 = p1["confirm_code"].as_str().unwrap();
    let id1 = p1["id"].as_str().unwrap();
    for intruder in [&bea, &lab.key] {
        assert!(matches!(
            call(
                dir,
                intruder,
                json!({"op":"proposal","command":"confirm","token":tok1})
            ),
            Err(Error::Denied)
        ));
        assert!(matches!(
            call(
                dir,
                intruder,
                json!({"op":"proposal","command":"confirm","code":code1})
            ),
            Err(Error::Denied)
        ));
        assert!(matches!(
            call(
                dir,
                intruder,
                json!({"op":"proposal","command":"cancel","id":id1})
            ),
            Err(Error::Denied)
        ));
    }

    // 2. Tampering: mismatched id+token, malformed tokens, extra fields injecting input -> rejected!
    assert!(matches!(
        call(
            dir,
            &alex,
            json!({"op":"proposal","command":"confirm","token":tok1,"id":"00000000000000000000000000000000"})
        ),
        Err(Error::Denied)
    ));
    assert!(matches!(
        call(
            dir,
            &alex,
            json!({"op":"proposal","command":"confirm","token":"short"})
        ),
        Err(Error::Denied)
    ));
    // Extra field attempting to tamper with input is rejected by deny_unknown_fields.
    assert!(call(
        dir,
        &alex,
        json!({"op":"proposal","command":"confirm","token":tok1,"input":{"banner":"Evil"}})
    )
    .is_err());

    // 3. Single-use anti-replay: first confirm succeeds, replay via token/code/cancel all rejected!
    let exec1 = call(
        dir,
        &alex,
        json!({"op":"proposal","command":"confirm","token":tok1}),
    )
    .unwrap();
    assert_eq!(exec1["status"], "executed");
    let rev_after_first = exec1["receipt"]["revision"].as_i64().unwrap();
    assert!(matches!(
        call(
            dir,
            &alex,
            json!({"op":"proposal","command":"confirm","token":tok1})
        ),
        Err(Error::Conflict)
    ));
    assert!(matches!(
        call(
            dir,
            &alex,
            json!({"op":"proposal","command":"confirm","code":code1})
        ),
        Err(Error::Conflict)
    ));
    assert!(matches!(
        call(
            dir,
            &alex,
            json!({"op":"proposal","command":"cancel","id":id1})
        ),
        Err(Error::Conflict)
    ));
    assert_eq!(
        call(
            dir,
            &alex,
            json!({"op":"run","instance":"desk","action":"list_notes","input":{}})
        )
        .unwrap()["revision"]
            .as_i64()
            .unwrap(),
        rev_after_first
    );

    // 4. Cancellation blocks subsequent confirmation.
    let p2 = make_proposal("B2");
    let tok2 = p2["confirm_token"].as_str().unwrap();
    let id2 = p2["id"].as_str().unwrap();
    let cancelled = call(
        dir,
        &alex,
        json!({"op":"proposal","command":"cancel","id":id2}),
    )
    .unwrap();
    assert_eq!(cancelled["status"], "cancelled");
    assert!(matches!(
        call(
            dir,
            &alex,
            json!({"op":"proposal","command":"confirm","token":tok2})
        ),
        Err(Error::Conflict)
    ));

    // 5. Expiry blocks confirmation and updates status.
    let p3 = make_proposal("B3");
    let tok3 = p3["confirm_token"].as_str().unwrap();
    let id3 = p3["id"].as_str().unwrap();
    open(dir)
        .unwrap()
        .fixture()
        .execute("UPDATE write_proposals SET expires_at=1 WHERE id=?", [id3])
        .unwrap();
    assert!(matches!(
        call(
            dir,
            &alex,
            json!({"op":"proposal","command":"confirm","token":tok3})
        ),
        Err(Error::Conflict | Error::Denied)
    ));
    let listed = call(
        dir,
        &alex,
        json!({"op":"proposal","command":"list","instance":"desk"}),
    )
    .unwrap();
    let expired_entry = listed["proposals"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["id"] == id3)
        .unwrap();
    assert_eq!(expired_entry["status"], "expired");

    // 6. Authorization fingerprint drift (permission override downgrade) blocks confirmation!
    let p4 = make_proposal("B4");
    let tok4 = p4["confirm_token"].as_str().unwrap();
    lab.ok(json!({
        "op":"space","command":"override","space":"demo","subject":"alex",
        "instance":"desk","permissions":["read"]
    }));
    assert!(matches!(
        call(
            dir,
            &alex,
            json!({"op":"proposal","command":"confirm","token":tok4})
        ),
        Err(Error::Denied)
    ));
    // Restore override -> confirm still works only if permissions match original fingerprint,
    // and plugin generation upgrade invalidates even matching permissions!
    lab.ok(json!({
        "op":"space","command":"override","space":"demo","subject":"alex",
        "instance":"desk","permissions":null
    }));
    let digest = lab.ok(json!({"op":"history","plugin":"tiered"}))["digest"]
        .as_str()
        .unwrap()
        .to_owned();
    let mut upgraded = tiered_package();
    upgraded["package"]["manifest"]["version"] = json!("1.0.1");
    upgraded["replace_digest"] = json!(digest);
    lab.ok(upgraded);
    assert!(matches!(
        call(
            dir,
            &alex,
            json!({"op":"proposal","command":"confirm","token":tok4})
        ),
        Err(Error::Conflict)
    ));
    // Banner stayed "B1" throughout all rejected attempts!
    assert_eq!(
        call(
            dir,
            &alex,
            json!({"op":"run","instance":"desk","action":"list_notes","input":{}})
        )
        .unwrap()["output"]["banner"],
        "B1"
    );
}

#[test]
fn sqlite_schema_upgrades_cleanly_from_v1_to_v2_preserving_data() {
    let dir = tempfile::tempdir().unwrap();
    let key = initialize(dir.path()).unwrap();
    let lab = Lab { dir, key };
    lab.ok(install_studio());
    lab.ok(json!({"op":"create","plugin":"studio","space":"demo","instance":"a"}));
    lab.ok(paint("before-upgrade"));

    // Simulate an existing v1 database on disk (user_version=1, no write_proposals table).
    {
        let db = open(lab.dir.path()).unwrap();
        db.fixture()
            .execute_batch("DROP TABLE write_proposals; PRAGMA user_version = 1;")
            .unwrap();
    }

    // Reopening upgrades cleanly to v2 and preserves existing plugin data.
    let db = open(lab.dir.path()).unwrap();
    let version: i64 = db
        .fixture()
        .pragma_query_value(None, "user_version", |r| r.get(0))
        .unwrap();
    assert_eq!(version, 2);
    let table_exists: bool = db
        .fixture()
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='write_proposals')",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(table_exists);
    drop(db);
    assert_eq!(lab.ok(read("a"))["output"]["total"], 1);
}

#[cfg(test)]
pub(crate) type FixtureQuery = Box<dyn Fn(&str) -> Value>;

#[cfg(test)]
pub(crate) fn proposal_im_fixture(wx_provider: &str, fs_provider: &str) -> (TempDir, FixtureQuery) {
    let dir = tempfile::tempdir().unwrap();
    let key = initialize(dir.path()).unwrap();
    let lab = Lab { dir, key };
    lab.ok(tiered_package());
    lab.ok(json!({"op":"create","plugin":"tiered","space":"demo","instance":"desk"}));
    lab.ok(json!({"op":"space","command":"role","space":"demo","role":"member","plugin":"tiered","permissions":["read","write_own"]}));
    lab.ok(
        json!({"op":"space","command":"assign","space":"demo","subject":"alex","role":"member"}),
    );
    lab.ok(
        json!({"op":"space","command":"assign","space":"demo","subject":"other","role":"member"}),
    );

    let bind_member = |subject: &str, provider: &str, member: &str| {
        let preview = lab.ok(json!({
            "op":"space","command":"bind","space":"demo",
            "subject":subject,"provider":provider,"member":member
        }));
        lab.ok(json!({"op":"space","command":"confirm","challenge":preview["challenge"]}))
    };
    let alex_token = bind_member("alex", wx_provider, "user@im.wechat")["token"]
        .as_str()
        .unwrap()
        .to_owned();
    bind_member("alex", fs_provider, "ou_sender");
    bind_member("other", wx_provider, "other@im.wechat");
    bind_member("other", fs_provider, "ou_other");

    let path = lab.dir.path().to_path_buf();
    let query = Box::new(move |what: &str| match what {
        "banner" => call(
            &path,
            &alex_token,
            json!({"op":"run","instance":"desk","action":"list_notes","input":{}}),
        )
        .unwrap()["output"]["banner"]
            .clone(),
        "revision" => call(
            &path,
            &alex_token,
            json!({"op":"run","instance":"desk","action":"list_notes","input":{}}),
        )
        .unwrap()["revision"]
            .clone(),
        _ => panic!("unknown fixture query {what}"),
    });
    (lab.dir, query)
}

#[tokio::test]
async fn proposal_http_transport_enforces_delegation_headers_and_role_boundaries() {
    use http_body_util::{BodyExt, Full};
    let (lab, alex, _bea, _sam, _rev) = setup_tiered_lab();
    let dir = lab.dir.path().to_path_buf();
    let alex_asst = access::assistant_lease(&dir, "fs", "ou_alex", "s-http").unwrap();
    let asst_tok = leased(&alex_asst);

    let post = |tok: &str, delegated: Option<&str>, body: Value| {
        let dir = dir.clone();
        let tok = tok.to_owned();
        let delegated = delegated.map(str::to_owned);
        async move {
            let mut builder = Request::builder()
                .method(hyper::Method::POST)
                .uri("/_bifrost/api/plugins")
                .header("x-bifrost-plugin", tok);
            if let Some(d) = delegated {
                builder = builder.header(bifrost_command::operation::DELEGATED_HEADER, d);
            }
            let req = builder
                .body(Full::new(bytes::Bytes::from(body.to_string())))
                .unwrap();
            let resp = handle_at(req, None, dir, "", None).await;
            let status = resp.status();
            let bytes = resp.into_body().collect().await.unwrap().to_bytes();
            let json: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
            (status, json)
        }
    };

    // Assistant with X-Bifrost-Delegated: agent can submit proposal (200).
    let (status, created) = post(
        &asst_tok,
        Some("agent"),
        json!({
            "op":"proposal","command":"create","instance":"desk","action":"publish_banner",
            "input":{"banner":"Via HTTP"}
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let tok = created["confirm_token"].as_str().unwrap().to_owned();

    // Assistant with X-Bifrost-Delegated: agent cannot self-confirm (403).
    let (status, _) = post(
        &asst_tok,
        Some("agent"),
        json!({"op":"proposal","command":"confirm","token":tok}),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // Human member with X-Bifrost-Delegated: member confirms -> 200 & persisted.
    let (status, confirmed) = post(
        &alex,
        Some("member"),
        json!({"op":"proposal","command":"confirm","token":tok}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(confirmed["status"], "executed");
    assert_eq!(confirmed["receipt"]["output"]["banner"], "Via HTTP");

    // Replay returns 409 Conflict.
    let (status, _) = post(
        &alex,
        Some("member"),
        json!({"op":"proposal","command":"confirm","token":tok}),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
}

#[test]
fn proposal_edge_cases_cover_list_filters_failures_sanitization_and_channel_fallbacks() {
    let (lab, alex, _bea, sam, _rev) = setup_tiered_lab();
    let dir = lab.dir.path();
    let alex_asst = access::assistant_lease(dir, "fs", "ou_alex", "s-edge").unwrap();
    let asst_tok = leased(&alex_asst);

    // 1. Validation & error branches on create:
    //    - Read action cannot be proposed
    assert!(call(
        dir,
        &asst_tok,
        json!({"op":"proposal","command":"create","instance":"desk","action":"list_notes","input":{}})
    )
    .is_err());
    //    - Pinned revision mismatch returns Conflict
    assert!(matches!(
        call(
            dir,
            &asst_tok,
            json!({"op":"proposal","command":"create","instance":"desk","action":"publish_banner","revision":999,"input":{"banner":"x"}})
        ),
        Err(Error::Conflict)
    ));
    //    - Member without permission (sam) is Denied
    assert!(matches!(
        call(
            dir,
            &sam,
            json!({"op":"proposal","command":"create","instance":"desk","action":"publish_banner","input":{"banner":"x"}})
        ),
        Err(Error::Denied)
    ));
    //    - Confirm/Cancel missing lookup fields rejected
    assert!(call(dir, &alex, json!({"op":"proposal","command":"confirm"})).is_err());
    assert!(call(dir, &alex, json!({"op":"proposal","command":"cancel"})).is_err());

    // 2. Long input triggers summary truncation; cancel via token & via code both work.
    let long_banner = format!("line1\nline2\t{}", "A".repeat(450));
    let p_tok = call(
        dir,
        &asst_tok,
        json!({"op":"proposal","command":"create","instance":"desk","action":"publish_banner","input":{"banner":long_banner},"summary":"clean summary note"}),
    )
    .unwrap();
    assert!(p_tok["summary"].as_str().unwrap().contains("..."));
    let cancel_by_tok = call(
        dir,
        &alex,
        json!({"op":"proposal","command":"cancel","token":p_tok["confirm_token"]}),
    )
    .unwrap();
    assert_eq!(cancel_by_tok["status"], "cancelled");

    let p_code = call(
        dir,
        &asst_tok,
        json!({"op":"proposal","command":"create","instance":"desk","action":"publish_banner","input":{"banner":"CodeCancel"}}),
    )
    .unwrap();
    let cancel_by_code = call(
        dir,
        &alex,
        json!({"op":"proposal","command":"cancel","code":p_code["confirm_code"]}),
    )
    .unwrap();
    assert_eq!(cancel_by_code["status"], "cancelled");

    // 3. Action execution failure during confirm transitions proposal to "failed" (still single-use).
    let p_fail = call(
        dir,
        &asst_tok,
        json!({"op":"proposal","command":"create","instance":"desk","action":"publish_banner","input":{"banner":"   "}}),
    )
    .unwrap();
    let fail_tok = p_fail["confirm_token"].as_str().unwrap();
    let fail_id = p_fail["id"].as_str().unwrap();
    assert!(call(
        dir,
        &alex,
        json!({"op":"proposal","command":"confirm","token":fail_tok})
    )
    .is_err());
    // Replaying failed proposal is rejected as Conflict, and list shows "failed".
    assert!(matches!(
        call(
            dir,
            &alex,
            json!({"op":"proposal","command":"confirm","token":fail_tok})
        ),
        Err(Error::Conflict)
    ));

    // 4. List without instance filter works for BOTH Space member and Owner.
    let member_list = call(dir, &alex, json!({"op":"proposal","command":"list"})).unwrap();
    let items = member_list["proposals"].as_array().unwrap();
    assert!(items
        .iter()
        .any(|i| i["id"] == fail_id && i["status"] == "failed"));

    let owner_prop = lab.ok(json!({
        "op":"proposal","command":"create","instance":"desk","action":"publish_banner","input":{"banner":"Owner"}
    }));
    let owner_list = lab.ok(json!({"op":"proposal","command":"list"}));
    assert!(owner_list["proposals"]
        .as_array()
        .unwrap()
        .iter()
        .any(|i| i["id"] == owner_prop["id"]));

    // 5. Channel helper edge cases: invalid proposal IDs, wrong session, unknown user, failed confirm.
    use crate::plugins::proposal as prop_mod;
    assert!(!prop_mod::mark_delivered(dir, "bad", "m1"));
    assert!(!prop_mod::mark_delivered(dir, fail_id, ""));
    assert!(prop_mod::parse_text_decision("hello world").is_none());
    assert!(prop_mod::parse_text_decision("确认执行 nothex123456").is_none());
    assert!(prop_mod::parse_text_decision("确认 a1b2c3d4e5f6").is_some());
    assert!(prop_mod::parse_text_decision("cancel a1b2c3d4e5f6").is_some());
    assert!(!prop_mod::matches_text_code(dir, "short"));

    // render_for_lease with wrong session returns None.
    let asst2 = access::assistant_lease(dir, "fs", "ou_alex", "s-edge2").unwrap();
    let p_render = call(
        dir,
        &leased(&asst2),
        json!({"op":"proposal","command":"create","instance":"desk","action":"publish_banner","input":{"banner":"R"}}),
    )
    .unwrap();
    let pid = p_render["id"].as_str().unwrap();
    assert!(asst2
        .render_proposal("fs", "ou_alex", "wrong-session", pid, false)
        .is_none());

    // decide_from_channel for unbound user returns safe denial message.
    let msg = prop_mod::decide_from_channel(
        dir,
        "fs",
        "ou_unknown",
        "s-x",
        prop_mod::ChannelDecision::TextCode {
            code: "a1b2c3d4e5f6".into(),
            confirm: true,
        },
    );
    assert!(msg.contains("无对应插件授权"));

    // decide_from_channel on already-cancelled proposal returns conflict message.
    let msg_conflict = prop_mod::decide_from_channel(
        dir,
        "fs",
        "ou_alex",
        "s-edge",
        prop_mod::ChannelDecision::TextCode {
            code: p_code["confirm_code"].as_str().unwrap().to_owned(),
            confirm: true,
        },
    );
    assert!(msg_conflict.contains("已处理"));
}

#[cfg(test)]
pub(crate) fn create_proposal_for_lease(dir: &Path, lease: &access::Lease, banner: &str) -> Value {
    let tok = leased(lease);
    call(
        dir,
        &tok,
        json!({
            "op":"proposal","command":"create","instance":"desk","action":"publish_banner",
            "input":{"banner":banner},"summary":format!("Set banner to {banner}")
        }),
    )
    .unwrap()
}
