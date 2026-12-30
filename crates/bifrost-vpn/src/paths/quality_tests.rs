use super::*;
use quality::*;

fn smart_config() -> Value {
    json!({
        "outbounds": [
            {"type":"shadowsocks","tag":"node-a","server":"127.0.0.1","server_port":3031,"method":"aes-256-gcm","password":"secret-test-value"},
            {"type":"shadowsocks","tag":"node-b","server":"127.0.0.1","server_port":3032,"method":"aes-256-gcm","password":"secret-test-value"},
            {"type":"shadowsocks","tag":"node-c","server":"127.0.0.1","server_port":3033,"method":"aes-256-gcm","password":"secret-test-value"},
            {"type":"urltest","tag":"smart-pool","outbounds":["node-a","node-b","node-c"],"interval":"1m","tolerance":40,"interrupt_exist_connections":true},
            {"type":"selector","tag":"manual","outbounds":["node-a","node-b","smart-pool"],"default":"smart-pool"}
        ],
        "route": {"final": "smart-pool"}
    })
}

fn parse_graph(v: Value) -> Graph {
    Graph::parse(v["outbounds"].as_array().unwrap()).unwrap()
}

#[test]
fn quality_ewma_jitter_loss_error_and_score_behave_monotonically() {
    let mut q = NodeQuality::default();
    let t0 = Instant::now();
    assert!(!q.has_samples());
    assert_eq!(q.health_score(false, t0), 80);
    assert_eq!(q.health_score(true, t0), 0);
    assert_eq!(q.status_label(true, t0), "disabled");

    q.record_probe_success(20, t0);
    assert!(q.has_samples());
    assert_eq!(q.ewma_rtt_ms, Some(20.0));
    assert_eq!(q.jitter_ms, Some(0.0));
    assert_eq!(q.last_rtt_ms, Some(20));
    assert_eq!(q.health_score(false, t0), 100);
    assert_eq!(q.status_label(false, t0), "healthy");

    // Large latency jump increases both EWMA RTT and jitter, lowering score.
    q.record_connect_success(300, t0);
    assert!(q.ewma_rtt_ms.unwrap() > 20.0);
    assert!(q.jitter_ms.unwrap() > 0.0);
    let after_jump = q.health_score(false, t0);
    assert!(after_jump < 100);

    // Failures raise loss/error rates and degrade score.
    assert!(!q.record_probe_failure(true, t0));
    assert_eq!(q.probe_timeouts, 1);
    assert!(q.loss_rate > 0.0);
    assert!(!q.record_connect_failure(true, t0));
    assert_eq!(q.connect_timeouts, 1);
    assert!(q.error_rate > 0.0);
    assert!(q.health_score(false, t0) < after_jump);

    let rep = q.report(false, t0);
    assert_eq!(rep["probe_attempts"], 2);
    assert_eq!(rep["probe_failures"], 1);
    assert_eq!(rep["probe_timeouts"], 1);
    assert_eq!(rep["connect_attempts"], 2);
    assert_eq!(rep["connect_errors"], 1);
    assert_eq!(rep["connect_timeouts"], 1);
    assert_eq!(rep["circuit_state"], "closed");
}

#[test]
fn circuit_breaker_backoff_half_open_and_recovery_lifecycle() {
    let mut q = NodeQuality::default();
    let t0 = Instant::now();

    assert_eq!(cooldown_for_trips(1), Duration::from_secs(15));
    assert_eq!(cooldown_for_trips(2), Duration::from_secs(30));
    assert_eq!(cooldown_for_trips(3), Duration::from_secs(60));
    assert_eq!(cooldown_for_trips(4), Duration::from_secs(120));
    assert_eq!(cooldown_for_trips(5), Duration::from_secs(180));
    assert_eq!(cooldown_for_trips(99), Duration::from_secs(180));

    // Three consecutive failures trip the circuit breaker.
    assert!(!q.record_connect_failure(false, t0));
    assert!(!q.record_forward_result(false, t0));
    assert!(q.record_probe_failure(true, t0));
    assert!(q.is_open(t0));
    assert!(!q.is_half_open(t0));
    assert_eq!(q.trips(), 1);
    assert_eq!(q.circuit_label(t0), "open");
    assert_eq!(q.status_label(false, t0), "circuit_open");
    assert_eq!(q.health_score(false, t0), 0);
    assert!(q.cooldown_remaining_ms(t0) > 0);

    // Additional failure while already open before expiry does not double-trip.
    assert!(!q.record_connect_failure(false, t0 + Duration::from_secs(5)));
    assert_eq!(q.trips(), 1);

    // Once cooldown expires, advance_circuit moves Open -> HalfOpen.
    let t1 = t0 + Duration::from_secs(16);
    assert!(q.is_half_open(t1));
    assert!(!q.is_open(t1));
    assert_eq!(q.cooldown_remaining_ms(t1), 0);
    assert!(q.advance_circuit(t1));
    assert!(!q.advance_circuit(t1));
    assert_eq!(q.circuit_label(t1), "half_open");
    assert_eq!(q.status_label(false, t1), "half_open");
    assert!(q.health_score(false, t1) <= 45);

    // A failure in HalfOpen re-opens with exponential backoff (trips = 2 -> 30s).
    assert!(q.record_probe_failure(false, t1));
    assert_eq!(q.trips(), 2);
    assert!(q.is_open(t1));
    assert_eq!(q.cooldown_remaining_ms(t1), 30_000);

    // A failure right after expiry without explicit advance_circuit also escalates backoff.
    let t2 = t1 + Duration::from_secs(31);
    assert!(q.record_connect_failure(false, t2));
    assert_eq!(q.trips(), 3);
    assert_eq!(q.cooldown_remaining_ms(t2), 60_000);

    // Advance into HalfOpen and recover via forward success.
    let t3 = t2 + Duration::from_secs(61);
    assert!(q.advance_circuit(t3));
    assert!(!q.record_forward_result(true, t3));
    assert_eq!(q.circuit_label(t3), "closed");
    assert_eq!(q.trips(), 0);
    assert_eq!(q.consecutive_failures, 0);

    // Poor score classification when high RTT + loss + errors exist while closed.
    let mut poor = NodeQuality::default();
    poor.record_probe_success(900, t3);
    for _ in 0..8 {
        poor.loss_rate = 0.9;
        poor.error_rate = 0.9;
    }
    assert!(poor.health_score(false, t3) < 40);
    assert_eq!(poor.status_label(false, t3), "poor");

    poor.reset_circuit();
    assert_eq!(poor.trips(), 0);
}

#[test]
fn choose_member_enforces_hysteresis_dwell_failover_and_cooldown_fallback() {
    let t0 = Instant::now();
    let mk =
        |member, enabled, score, rtt_ms, circuit_open, cooldown_remaining_ms, probe_ok| Candidate {
            member,
            enabled,
            score,
            rtt_ms,
            circuit_open,
            cooldown_remaining_ms,
            probe_ok,
        };

    // Empty enabled candidates -> None.
    assert!(choose_member(
        0,
        None,
        50,
        MIN_DWELL,
        SCORE_HYSTERESIS,
        &[mk(0, false, 0, None, false, 0, None)],
        t0,
    )
    .is_none());

    // Initial probe selects better node immediately.
    let cands = vec![
        mk(0, true, 75, Some(120.0), false, 0, Some(true)),
        mk(1, true, 92, Some(30.0), false, 0, Some(true)),
    ];
    let init = choose_member(0, None, 50, MIN_DWELL, SCORE_HYSTERESIS, &cands, t0).unwrap();
    assert_eq!(
        init,
        Choice {
            member: 1,
            reason: "initial_probe",
            switched: true
        }
    );

    // Within minimum dwell window, healthy current node does NOT switch even for higher score.
    let within_dwell = choose_member(
        0,
        Some(t0),
        50,
        MIN_DWELL,
        SCORE_HYSTERESIS,
        &cands,
        t0 + Duration::from_secs(10),
    );
    assert!(within_dwell.is_none());
    assert!(dwell_remaining_ms(Some(t0), MIN_DWELL, t0 + Duration::from_secs(10)) > 0);
    assert_eq!(dwell_remaining_ms(None, MIN_DWELL, t0), 0);

    // After dwell expires, minor score delta below hysteresis does NOT switch.
    let small_delta = vec![
        mk(0, true, 85, Some(50.0), false, 0, Some(true)),
        mk(1, true, 90, Some(45.0), false, 0, Some(true)),
    ];
    assert!(choose_member(
        0,
        Some(t0),
        50,
        MIN_DWELL,
        SCORE_HYSTERESIS,
        &small_delta,
        t0 + Duration::from_secs(35),
    )
    .is_none());

    // After dwell expires, score delta >= hysteresis upgrades cleanly.
    let upgraded = choose_member(
        0,
        Some(t0),
        50,
        MIN_DWELL,
        SCORE_HYSTERESIS,
        &cands,
        t0 + Duration::from_secs(35),
    )
    .unwrap();
    assert_eq!(
        upgraded,
        Choice {
            member: 1,
            reason: "quality_upgrade",
            switched: true
        }
    );

    // Circuit-open current node triggers immediate failover even inside dwell window.
    let open_cands = vec![
        mk(0, true, 0, Some(30.0), true, 15_000, None),
        mk(1, true, 82, Some(60.0), false, 0, None),
    ];
    let failover = choose_member(
        0,
        Some(t0),
        50,
        MIN_DWELL,
        SCORE_HYSTERESIS,
        &open_cands,
        t0 + Duration::from_secs(1),
    )
    .unwrap();
    assert_eq!(
        failover,
        Choice {
            member: 1,
            reason: "failover_circuit_open",
            switched: true
        }
    );

    // Probe failure on current node also triggers immediate failover.
    let probe_fail = vec![
        mk(0, true, 70, Some(30.0), false, 0, Some(false)),
        mk(1, true, 80, Some(60.0), false, 0, Some(true)),
    ];
    assert_eq!(
        choose_member(
            0,
            Some(t0),
            50,
            MIN_DWELL,
            SCORE_HYSTERESIS,
            &probe_fail,
            t0 + Duration::from_secs(1)
        )
        .unwrap()
        .reason,
        "failover_probe_failed"
    );

    // All enabled nodes open -> cooldown_fallback picks soonest cooldown.
    let all_open = vec![
        mk(0, true, 0, None, true, 30_000, Some(false)),
        mk(1, true, 0, None, true, 5_000, Some(false)),
    ];
    let fb = choose_member(
        0,
        Some(t0),
        50,
        MIN_DWELL,
        SCORE_HYSTERESIS,
        &all_open,
        t0 + Duration::from_secs(1),
    )
    .unwrap();
    assert_eq!(
        fb,
        Choice {
            member: 1,
            reason: "cooldown_fallback",
            switched: true
        }
    );
}

#[test]
fn graph_live_circuit_trip_fails_over_and_logs_decisions() {
    let g = parse_graph(smart_config());
    // smart-pool is index 3, initially selects node-a (0).
    let r0 = g.route(3).unwrap();
    assert_eq!(r0.path, [0]);

    // Give node-b healthy samples and trip node-a's circuit via live connect + forward failures.
    let rb = Route {
        path: vec![1],
        cancel: vec![],
    };
    g.record_connect_success(&rb, 25);
    g.record_forward_result(&rb, true);

    let ra = Route {
        path: vec![0],
        cancel: vec![],
    };
    g.record_connect_failure(&ra, true);
    g.record_connect_failure(&ra, false);
    // 3rd consecutive failure trips circuit and triggers immediate failover in smart-pool.
    g.record_forward_result(&ra, false);

    assert_eq!(g.route(3).unwrap().path, [1]);
    let report = g.report();
    assert_eq!(report[0]["quality"]["circuit_state"], "open");
    assert_eq!(report[1]["quality"]["status"], "healthy");
    assert_eq!(report[3]["selected"], 1);
    assert_eq!(report[3]["selected_tag"], "node-b");
    assert_eq!(report[3]["selection_reason"], "failover_circuit_open");

    let decisions = g.decisions_report();
    let arr = decisions.as_array().unwrap();
    assert_eq!(arr.len(), 1);
    assert_eq!(arr[0]["group_tag"], "smart-pool");
    assert_eq!(arr[0]["from_tag"], "node-a");
    assert_eq!(arr[0]["to_tag"], "node-b");
    assert_eq!(arr[0]["reason"], "failover_circuit_open");

    // Manual selector switch also logs a decision.
    assert!(g.select(4, 1).unwrap());
    let decisions = g.decisions_report();
    assert_eq!(decisions.as_array().unwrap().len(), 2);
    assert_eq!(decisions[1]["reason"], "manual_select");

    // Summary accurately reflects node health states.
    let summary = g.summary_report();
    assert_eq!(summary["total_nodes"], 3);
    assert_eq!(summary["circuit_open_nodes"], 1);
    assert!(summary["avg_health_score"].is_number());
    assert!(summary["avg_rtt_ms"].is_number());

    // Advancing circuits past cooldown moves node-a to half_open.
    let recovered = g.advance_expired_circuits(Instant::now() + Duration::from_secs(20));
    assert_eq!(recovered, vec![0]);
    assert_eq!(g.report()[0]["quality"]["circuit_state"], "half_open");

    // Re-enabling a disabled node resets its circuit.
    g.enable(0, false).unwrap();
    assert_eq!(g.report()[0]["quality"]["status"], "disabled");
    g.enable(0, true).unwrap();
    assert_eq!(g.report()[0]["quality"]["circuit_state"], "closed");

    // DecisionLog bounds entries to MAX_DECISIONS.
    let mut log = DecisionLog::default();
    for k in 0..(MAX_DECISIONS + 5) {
        log.push(DecisionRecord {
            timestamp: k as u64,
            group_index: 3,
            group_tag: "smart-pool".into(),
            from_index: 0,
            from_tag: "node-a".into(),
            to_index: 1,
            to_tag: "node-b".into(),
            reason: "quality_upgrade".into(),
            old_score: 70,
            new_score: 90,
        });
    }
    assert_eq!(log.snapshot().len(), MAX_DECISIONS);
}

#[test]
fn choose_member_handles_latency_upgrade_and_missing_current() {
    let t0 = Instant::now();
    let mk = |member, enabled, score, rtt_ms| Candidate {
        member,
        enabled,
        score,
        rtt_ms,
        circuit_open: false,
        cooldown_remaining_ms: 0,
        probe_ok: Some(true),
    };
    // Same score, but candidate 1 beats current 0 by > tolerance_ms -> quality_upgrade.
    let latency_cands = vec![mk(0, true, 85, Some(150.0)), mk(1, true, 85, Some(40.0))];
    let up = choose_member(
        0,
        Some(t0),
        50,
        MIN_DWELL,
        SCORE_HYSTERESIS,
        &latency_cands,
        t0 + Duration::from_secs(35),
    )
    .unwrap();
    assert_eq!(up.member, 1);
    assert_eq!(up.reason, "quality_upgrade");

    // Current member disabled -> failover_disabled immediately.
    let dis = vec![mk(0, false, 0, None), mk(1, true, 80, Some(50.0))];
    let fd = choose_member(0, Some(t0), 50, MIN_DWELL, SCORE_HYSTERESIS, &dis, t0).unwrap();
    assert_eq!(fd.member, 1);
    assert_eq!(fd.reason, "failover_disabled");

    // Current missing from candidate list -> failover_disabled.
    let missing = vec![mk(1, true, 80, None), mk(2, true, 80, Some(30.0))];
    let fm = choose_member(9, Some(t0), 50, MIN_DWELL, SCORE_HYSTERESIS, &missing, t0).unwrap();
    assert_eq!(fm.member, 2);
    assert_eq!(fm.reason, "failover_disabled");

    // Current is already best after dwell -> None.
    assert!(choose_member(
        1,
        Some(t0),
        50,
        MIN_DWELL,
        SCORE_HYSTERESIS,
        &latency_cands,
        t0 + Duration::from_secs(35),
    )
    .is_none());

    // Empty route feedback calls are safe no-ops.
    let g = parse_graph(smart_config());
    let empty = Route::default();
    g.record_connect_success(&empty, 10);
    g.record_connect_failure(&empty, false);
    g.record_forward_result(&empty, false);
    assert!(!g.reevaluate_group(999, None, t0));
    assert!(!g.reevaluate_group(0, None, t0));
    assert!(!g.reevaluate_group(4, None, t0));
}

#[test]
fn probeable_members_skips_open_circuits_until_half_open_recovery() {
    let g = parse_graph(smart_config());
    let t0 = Instant::now();
    // Initially both node 0 and node 1 are probeable.
    assert_eq!(g.probeable_members(&[0, 1], t0), vec![0, 1]);
    assert!(!g.is_circuit_open(0, t0));

    // Trip node 0 circuit breaker via 3 consecutive probe failures.
    for _ in 0..CIRCUIT_FAILURE_THRESHOLD {
        g.items[0]
            .state
            .lock()
            .unwrap()
            .quality
            .record_probe_failure(true, t0);
    }
    assert!(g.is_circuit_open(0, t0));
    assert!(!g.is_circuit_open(1, t0));
    // During the 15s cooldown window, node 0 must be excluded from probes.
    assert_eq!(
        g.probeable_members(&[0, 1], t0 + Duration::from_secs(5)),
        vec![1]
    );
    assert_eq!(
        g.probeable_members(&[0, 1], t0 + Duration::from_secs(14)),
        vec![1]
    );

    // Once cooldown expires, advance_expired_circuits transitions node 0 -> HalfOpen,
    // making it eligible for its half-open recovery probe.
    let t_recover = t0 + BASE_COOLDOWN + Duration::from_secs(1);
    assert_eq!(g.advance_expired_circuits(t_recover), vec![0]);
    assert!(!g.is_circuit_open(0, t_recover));
    assert_eq!(g.probeable_members(&[0, 1], t_recover), vec![0, 1]);

    // If the half-open probe fails, circuit re-opens with doubled 30s backoff and is skipped again.
    assert!(g.items[0]
        .state
        .lock()
        .unwrap()
        .quality
        .record_probe_failure(true, t_recover));
    assert!(g.is_circuit_open(0, t_recover + Duration::from_secs(20)));
    assert_eq!(
        g.probeable_members(&[0, 1], t_recover + Duration::from_secs(20)),
        vec![1]
    );
    let t_recover2 = t_recover + BASE_COOLDOWN * 2 + Duration::from_secs(1);
    assert_eq!(g.advance_expired_circuits(t_recover2), vec![0]);
    assert_eq!(g.probeable_members(&[0, 1], t_recover2), vec![0, 1]);
}
