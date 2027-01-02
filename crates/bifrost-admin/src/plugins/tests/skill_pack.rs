use super::*;

fn leased(lease: &access::Lease) -> String {
    let mut env = std::collections::BTreeMap::new();
    lease.attach(&mut env, None);
    env.remove("BIFROST_PLUGIN_AGENT_TOKEN").unwrap()
}

fn global_skill_pack(id: &str) -> Value {
    json!({
        "op": "install",
        "package": {
            "manifest": {
                "id": id,
                "title": "Ops Playbooks",
                "version": "1.0.0",
                "host": ">=0.0.243, <1",
                "kind": "skill_pack",
                "scope": "global"
            },
            "skills": {
                "skills/SKILL.md": "---\nname: ops-playbook\ndescription: Global incident triage guide.\ntags: ops, triage\n---\n# Incident Triage\nFollow the checklist.\n",
                "skills/templates/report.md": "# Incident Report\n- Severity:\n- Summary:\n",
                "skills/templates/postmortem.txt": "POSTMORTEM TEMPLATE\nTimeline:\nRoot cause:\n",
                "skills/review/SKILL.md": "---\nname: code-review-guide\ndescription: Code review checklist.\n---\n# Code Review\nCheck tests and edge cases.\n",
                "skills/review/templates/comment.txt": "Issue:\nFix:\nVerification:\n"
            }
        }
    })
}

fn workspace_skill_pack(id: &str, spaces: Value, permissions: Value, mounts: Value) -> Value {
    json!({
        "op": "install",
        "package": {
            "manifest": {
                "id": id,
                "title": "Workspace Standards",
                "version": "1.0.0",
                "host": ">=0.0.243, <1",
                "kind": "skill_pack",
                "scope": "workspace",
                "spaces": spaces,
                "permissions": permissions,
                "mounts": mounts
            },
            "skills": {
                "skills/SKILL.md": "---\nname: team-standards\ndescription: Team engineering standards.\n---\n# Team Standards\nWrite clear tests.\n",
                "skills/templates/rfc.md": "# RFC Template\n## Context\n"
            }
        }
    })
}

#[test]
fn skill_pack_and_templates_validation_rejects_scripts_and_invalid_shapes() {
    let dir = tempfile::tempdir().unwrap();
    let key = initialize(dir.path()).unwrap();
    let lab = Lab { dir, key };

    // 1. skill_pack with missing skills is rejected.
    let mut no_skills = global_skill_pack("bad-empty");
    no_skills["package"]["skills"] = json!({});
    lab.reject(no_skills);

    // 2. skill_pack with script, actions, views, or instance scope is rejected.
    let mut with_script = global_skill_pack("bad-script");
    with_script["package"]["script"] = json!("({ noop() { return {}; } })");
    lab.reject(with_script);

    let mut with_instance_scope = global_skill_pack("bad-scope");
    with_instance_scope["package"]["manifest"]["scope"] = json!("instance");
    lab.reject(with_instance_scope);

    // 3. spaces declared on non-workspace scope is rejected.
    let mut spaces_on_global = global_skill_pack("bad-spaces");
    spaces_on_global["package"]["manifest"]["spaces"] = json!(["team-a"]);
    lab.reject(spaces_on_global);

    // 4. Executable scripts inside templates/ or skills/ are strictly rejected!
    for bad_path in [
        "skills/templates/run.sh",
        "skills/templates/helper.py",
        "skills/templates/exec.js",
        "skills/templates/SKILL.md",
        "skills/references/plain.txt",
        "skills/templates/../escape.txt",
    ] {
        let mut bad = global_skill_pack("bad-template");
        bad["package"]["skills"][bad_path] = json!("#!/bin/sh\necho pwned\n");
        lab.reject(bad);
    }

    // 5. Hybrid plugin requires both non-empty skills AND executable actions/script.
    let mut bad_hybrid = install_studio();
    bad_hybrid["package"]["manifest"]["kind"] = json!("hybrid");
    lab.reject(bad_hybrid);

    // 6. Valid skill_pack installs cleanly without script/actions/views/data,
    //    and Op::Create rejects creating a runtime instance for a skill_pack.
    lab.ok(global_skill_pack("ops-pack"));
    lab.reject(json!({"op":"create","plugin":"ops-pack","space":"demo","instance":"x"}));

    // 7. Scope widening (workspace -> global) on upgrade requires confirm_permissions.
    lab.ok(workspace_skill_pack(
        "team-pack",
        json!(["alpha"]),
        json!([]),
        json!([]),
    ));
    let digest = lab.ok(json!({"op":"history","plugin":"team-pack"}))["digest"]
        .as_str()
        .unwrap()
        .to_owned();
    let mut widened = global_skill_pack("team-pack");
    widened["package"]["manifest"]["version"] = json!("1.1.0");
    widened["replace_digest"] = json!(digest);
    lab.reject(widened.clone());
    widened["confirm_permissions"] = json!(true);
    lab.ok(widened);
}

#[test]
fn skill_pack_without_instances_loads_for_owner_and_space_members_with_strict_isolation() {
    let dir = tempfile::tempdir().unwrap();
    let key = initialize(dir.path()).unwrap();
    let lab = Lab { dir, key };
    let path = lab.dir.path();

    // Install both a global skill_pack and a workspace-scoped skill_pack (alpha space only)
    // and a permission-gated workspace skill_pack (beta space, requires "guide" permission).
    // Note: ZERO business instances are created!
    lab.ok(global_skill_pack("ops-pack"));
    lab.ok(workspace_skill_pack(
        "alpha-pack",
        json!(["alpha"]),
        json!([]),
        json!([]),
    ));
    lab.ok(workspace_skill_pack(
        "beta-pack",
        json!(["beta"]),
        json!(["guide"]),
        json!([["guide"]]),
    ));

    // 1. Owner immediately sees all enabled scoped skill packs via skills API & catalog
    //    and can read both .md and .txt templates.
    let owner_skills = lab.ok(json!({"op":"skills"}));
    assert_eq!(owner_skills["skills"].as_array().unwrap().len(), 4);
    let txt_doc = lab.ok(json!({
        "op":"skills","instance":"ops-pack","path":"skills/templates/postmortem.txt"
    }));
    assert_eq!(txt_doc["untrusted"], true);
    assert_eq!(txt_doc["scope"], "global");
    assert!(txt_doc["content"]
        .as_str()
        .unwrap()
        .contains("POSTMORTEM TEMPLATE"));

    // 2. Owner IM Manager turn automatically receives owner_assistant_lease + prompt catalog
    //    + Worker read-only materialization (with 0o400 files including .txt templates),
    //    while an unbound stranger receives NO lease!
    let mut stranger_req = crate::im_gateway::external_cli::run_request_from_settings(
        "hi",
        Some("fs".into()),
        Some("fs:stranger".into()),
        &crate::im_gateway::external_cli::ExternalCliAgentSettings::default(),
    );
    assert!(
        crate::handlers::im_gateway::attach_manager_plugin_lease_and_instructions_with_owner(
            &mut stranger_req,
            path,
            "fs",
            "ou_stranger",
            "fs:stranger",
            None,
            false,
        )
        .is_none()
    );

    let mut owner_req = crate::im_gateway::external_cli::run_request_from_settings(
        "hi",
        Some("fs".into()),
        Some("fs:owner".into()),
        &crate::im_gateway::external_cli::ExternalCliAgentSettings::default(),
    );
    let owner_lease =
        crate::handlers::im_gateway::attach_manager_plugin_lease_and_instructions_with_owner(
            &mut owner_req,
            path,
            "fs",
            "ou_owner",
            "fs:owner",
            None,
            true,
        )
        .expect("verified IM owner should receive scoped skill pack lease");
    let owner_prompt = owner_req.instructions.as_deref().unwrap_or_default();
    assert!(owner_prompt.contains("instance=ops-pack scope=global skill=ops-playbook"));
    assert!(owner_prompt.contains("instance=alpha-pack scope=workspace skill=team-standards"));
    assert!(owner_prompt.contains("instance=beta-pack scope=workspace skill=team-standards"));

    let owner_tok = leased(&owner_lease);
    let owner_worker = access::worker_lease(path, &owner_tok, "fs", "fs:owner", "w-owner").unwrap();
    let owner_mat = owner_worker
        .materialize_skills()
        .expect("owner worker should materialize skill_pack skills");
    let materialized_txt = owner_mat
        .root_dir()
        .join("_global/ops-pack/skills/templates/postmortem.txt");
    let materialized_md = owner_mat
        .root_dir()
        .join("_workspace/alpha-pack/skills/templates/rfc.md");
    assert!(materialized_txt.is_file());
    assert!(materialized_md.is_file());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::symlink_metadata(&materialized_txt)
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o400
        );
    }
    drop(owner_mat);
    drop(owner_worker);
    drop(owner_lease);

    // 3. Space members (zero business instances!):
    //    - Bind alice to Space "alpha" (role on alpha-pack with empty perms)
    //    - Bind bob to Space "beta" (role on beta-pack with ["guide"])
    lab.ok(json!({"op":"space","command":"role","space":"alpha","role":"eng","plugin":"alpha-pack","permissions":[]}));
    lab.ok(json!({"op":"space","command":"assign","space":"alpha","subject":"alice","role":"eng"}));
    let alice_bind = lab.ok(json!({"op":"space","command":"bind","space":"alpha","subject":"alice","provider":"fs","member":"ou_alice"}));
    let alice_token = lab
        .ok(json!({"op":"space","command":"confirm","challenge":alice_bind["challenge"]}))["token"]
        .as_str()
        .unwrap()
        .to_owned();

    lab.ok(json!({"op":"space","command":"role","space":"beta","role":"reviewer","plugin":"beta-pack","permissions":["guide"]}));
    lab.ok(
        json!({"op":"space","command":"assign","space":"beta","subject":"bob","role":"reviewer"}),
    );
    let bob_bind = lab.ok(json!({"op":"space","command":"bind","space":"beta","subject":"bob","provider":"fs","member":"ou_bob"}));
    let bob_token = lab
        .ok(json!({"op":"space","command":"confirm","challenge":bob_bind["challenge"]}))["token"]
        .as_str()
        .unwrap()
        .to_owned();

    // Alice (alpha) sees ops-pack (global) + alpha-pack (workspace=alpha), NEVER beta-pack!
    let alice_lease = access::assistant_lease(path, "fs", "ou_alice", "s-alice")
        .expect("alice should get assistant lease without business instances");
    let alice_prompt = alice_lease.skills_catalog_prompt().unwrap();
    assert!(alice_prompt.contains("instance=ops-pack scope=global"));
    assert!(alice_prompt.contains("instance=alpha-pack scope=workspace"));
    assert!(!alice_prompt.contains("beta-pack"));
    assert!(call(
        path,
        &alice_token,
        json!({"op":"skills","instance":"beta-pack","path":"skills/SKILL.md"})
    )
    .is_err());

    // Bob (beta) sees ops-pack (global) + beta-pack (workspace=beta with guide), NEVER alpha-pack!
    let bob_lease = access::assistant_lease(path, "fs", "ou_bob", "s-bob")
        .expect("bob should get assistant lease without business instances");
    let bob_prompt = bob_lease.skills_catalog_prompt().unwrap();
    assert!(bob_prompt.contains("instance=ops-pack scope=global"));
    assert!(bob_prompt.contains("instance=beta-pack scope=workspace"));
    assert!(!bob_prompt.contains("alpha-pack"));
    assert!(call(
        path,
        &bob_token,
        json!({"op":"skills","instance":"alpha-pack","path":"skills/SKILL.md"})
    )
    .is_err());

    // Worker spawned from Alice materializes ONLY ops-pack + alpha-pack (never beta-pack).
    let alice_worker =
        access::worker_lease(path, &leased(&alice_lease), "fs", "s-alice", "w-alice").unwrap();
    let alice_mat = alice_worker.materialize_skills().unwrap();
    assert!(alice_mat
        .root_dir()
        .join("_global/ops-pack/skills/SKILL.md")
        .is_file());
    assert!(alice_mat
        .root_dir()
        .join("_workspace/alpha-pack/skills/SKILL.md")
        .is_file());
    assert!(!alice_mat.root_dir().join("_workspace/beta-pack").exists());

    // 4. Disable & uninstall immediately invalidate skills and clean up materialized files!
    let alice_mat_dir = alice_mat.root_dir().to_path_buf();
    lab.ok(json!({"op":"disable","plugin":"alpha-pack"}));
    skills::cleanup_all_materialized(path);
    assert!(!alice_mat_dir.exists());
    assert!(!alice_lease
        .skills_catalog_prompt()
        .unwrap()
        .contains("alpha-pack"));
    assert!(call(
        path,
        &alice_token,
        json!({"op":"skills","instance":"alpha-pack","path":"skills/SKILL.md"})
    )
    .is_err());

    // Uninstall ops-pack too -> alice now has ZERO accessible skill packs!
    lab.ok(json!({"op":"uninstall","plugin":"ops-pack"}));
    assert!(alice_lease.skills_catalog_prompt().is_none());
    assert!(access::assistant_lease(path, "fs", "ou_alice", "s-alice-2").is_none());

    // Re-enabling alpha-pack restores access immediately.
    lab.ok(json!({"op":"enable","plugin":"alpha-pack"}));
    assert!(alice_lease
        .skills_catalog_prompt()
        .unwrap()
        .contains("alpha-pack"));

    drop(alice_mat);
    drop(alice_worker);
    drop(alice_lease);
    drop(bob_lease);
}

#[test]
fn hybrid_plugin_with_global_scope_exposes_skills_without_instance_and_upgrades_cleanly() {
    let dir = tempfile::tempdir().unwrap();
    let key = initialize(dir.path()).unwrap();
    let lab = Lab { dir, key };
    let path = lab.dir.path();

    let mut hybrid = install_studio();
    hybrid["package"]["manifest"]["kind"] = json!("hybrid");
    hybrid["package"]["manifest"]["scope"] = json!("global");
    hybrid["package"]["skills"] = json!({
        "skills/SKILL.md": "---\nname: studio-global\ndescription: Global studio overview.\n---\n# Studio\nOverview.\n",
        "skills/templates/swatch.txt": "NAME=\nCOLOR=#000000\n"
    });
    lab.ok(hybrid);

    // Owner sees hybrid plugin's global skill even with ZERO instances created.
    let owner_skills = lab.ok(json!({"op":"skills","instance":"studio"}));
    assert_eq!(owner_skills["skills"].as_array().unwrap().len(), 1);
    assert_eq!(owner_skills["skills"][0]["scope"], "global");

    // Once an instance IS created, instance-scoped discovery takes over without duplicate entries.
    lab.ok(json!({"op":"create","plugin":"studio","space":"demo","instance":"a"}));
    let after_create = lab.ok(json!({"op":"skills"}));
    assert_eq!(after_create["skills"].as_array().unwrap().len(), 1);
    assert_eq!(after_create["skills"][0]["instance"], "a");

    // Owner assistant lease sees the global hybrid skill pack too.
    let owner_lease = access::owner_assistant_lease(path, "fs", "ou_owner", "s-hybrid").unwrap();
    let prompt = owner_lease.skills_catalog_prompt().unwrap();
    assert!(prompt.contains("skill=studio-global"));
    drop(owner_lease);
}

#[test]
fn scoped_skill_pack_permission_gated_global_direct_mount_and_catalog_listing() {
    let dir = tempfile::tempdir().unwrap();
    let key = initialize(dir.path()).unwrap();
    let lab = Lab { dir, key };
    let path = lab.dir.path();

    // No scoped skills yet -> owner_assistant_lease returns None.
    assert!(access::owner_assistant_lease(path, "fs", "ou_owner", "s-none").is_none());

    // 1. Permission-gated global skill_pack + open workspace pack (no manifest spaces, granted via space role).
    lab.ok(json!({
        "op": "install",
        "package": {
            "manifest": {
                "id": "gated-global",
                "title": "Gated Global",
                "version": "1.0.0",
                "host": ">=0.0.243, <1",
                "kind": "skill_pack",
                "scope": "global",
                "permissions": ["read_ops"],
                "mounts": [["read_ops"]]
            },
            "skills": {
                "skills/SKILL.md": "---\nname: gated-ops\ndescription: Permission-gated global ops.\n---\n# Gated\nOps.\n"
            }
        }
    }));
    lab.ok(workspace_skill_pack(
        "role-only-ws",
        json!([]),
        json!([]),
        json!([]),
    ));
    lab.ok(global_skill_pack("open-global"));

    // Owner Op::List includes kind & scope in catalog_plugins.
    let catalog = lab.ok(json!({"op":"list"}));
    let plugins = catalog["plugins"].as_array().unwrap();
    assert!(plugins
        .iter()
        .any(|p| p["id"] == "gated-global" && p["kind"] == "skill_pack" && p["scope"] == "global"));

    // Space member with role on gated-global and role-only-ws sees both + open-global.
    lab.ok(json!({"op":"space","command":"role","space":"ops","role":"sre","plugin":"gated-global","permissions":["read_ops"]}));
    lab.ok(json!({"op":"space","command":"role","space":"ops","role":"sre","plugin":"role-only-ws","permissions":[]}));
    lab.ok(json!({"op":"space","command":"assign","space":"ops","subject":"carol","role":"sre"}));
    let carol_bind = lab.ok(json!({"op":"space","command":"bind","space":"ops","subject":"carol","provider":"fs","member":"ou_carol"}));
    let carol_tok = lab
        .ok(json!({"op":"space","command":"confirm","challenge":carol_bind["challenge"]}))["token"]
        .as_str()
        .unwrap()
        .to_owned();

    let carol_lease = access::assistant_lease(path, "fs", "ou_carol", "s-carol").unwrap();
    let carol_prompt = carol_lease.skills_catalog_prompt().unwrap();
    assert!(carol_prompt.contains("instance=gated-global scope=global"));
    assert!(carol_prompt.contains("instance=role-only-ws scope=workspace"));
    assert!(carol_prompt.contains("instance=open-global scope=global"));

    // Carol's direct Space token also discovers gated-global & role-only-ws.
    let carol_skills = call(path, &carol_tok, json!({"op":"skills"})).unwrap();
    assert_eq!(carol_skills["skills"].as_array().unwrap().len(), 4);

    // Space member in another Space without role on gated-global/role-only-ws sees ONLY open-global.
    lab.ok(install_studio());
    lab.ok(json!({"op":"create","plugin":"studio","space":"other","instance":"st1"}));
    let direct = lab.ok(json!({"op":"mount","instance":"st1","provider":"wx","member":"direct_u","permissions":["browse"]}));
    let direct_tok = direct["token"].as_str().unwrap();
    let direct_skills = call(path, direct_tok, json!({"op":"skills"})).unwrap();
    assert!(direct_skills["skills"]
        .as_array()
        .unwrap()
        .iter()
        .any(|s| s["instance"] == "open-global"));
    assert!(!direct_skills["skills"]
        .as_array()
        .unwrap()
        .iter()
        .any(|s| s["instance"] == "gated-global" || s["instance"] == "role-only-ws"));
}
