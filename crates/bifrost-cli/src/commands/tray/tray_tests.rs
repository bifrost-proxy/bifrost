    use super::*;
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;
    use std::sync::{Arc, Mutex};
    use std::time::Instant;

    fn spawn_test_http_server(
        responses: Vec<(&'static str, &'static str)>,
    ) -> (String, Arc<Mutex<Vec<String>>>, thread::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let seen_for_thread = Arc::clone(&seen);
        let handle = thread::spawn(move || {
            for (status_line, body) in responses {
                // A TCP probe has no request. Only consume a fixture after all
                // headers of the tray's bodyless GET or PUT have arrived.
                let mut stream = loop {
                    let (stream, _) = listener.accept().unwrap();
                    stream.set_read_timeout(Some(HTTP_READ_TIMEOUT)).unwrap();
                    let mut lines = BufReader::new(&stream).lines();
                    let Some(first_line) = lines.next() else {
                        continue;
                    };
                    let request = first_line.unwrap();
                    assert!(lines.any(|line| line.unwrap().is_empty()), "truncated request");
                    seen_for_thread.lock().unwrap().push(request);
                    break stream;
                };
                let response = format!(
                    "{status_line}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                stream.write_all(response.as_bytes()).unwrap();
            }
        });
        (format!("http://{addr}/_bifrost/"), seen, handle)
    }

    #[test]
    fn tray_mock_waits_for_complete_headers_after_an_empty_probe() {
        let (url, seen, handle) = spawn_test_http_server(vec![("HTTP/1.1 200 OK", "ok")]);
        let addr = url.strip_prefix("http://").unwrap().split('/').next().unwrap();
        drop(std::net::TcpStream::connect(addr).unwrap());
        let mut stream = std::net::TcpStream::connect(addr).unwrap();
        stream.set_read_timeout(Some(HTTP_READ_TIMEOUT)).unwrap();
        let long_header = "x".repeat(4096);
        write!(stream, "PUT /rule HTTP/1.1\r\nHost: localhost\r\nX-Test: {long_header}\r\n").unwrap();
        stream.write_all(b"Content-Length: 0\r\n\r\n").unwrap();
        let mut response = String::new();
        stream.read_to_string(&mut response).unwrap();
        handle.join().unwrap();
        assert!(response.ends_with("\r\n\r\nok"));
        assert_eq!(*seen.lock().unwrap(), ["PUT /rule HTTP/1.1"]);
    }

    fn sample_runtime() -> RuntimeInfo {
        RuntimeInfo {
            pid: 1234,
            port: 8800,
            socks5_port: Some(1080),
            host: Some("127.0.0.1".to_string()),
            started_at_ms: None,
            start_mode: runtime::RuntimeStartMode::Unknown,
            binary_path: None,
        }
    }

    #[test]
    fn desktop_shutdown_request_accepts_only_desktop_shell_executables() {
        assert!(is_bifrost_desktop_executable(Path::new(
            "/Applications/Bifrost.app/Contents/MacOS/bifrost-desktop"
        )));
        assert!(is_bifrost_desktop_executable(Path::new(
            "bifrost-desktop.exe"
        )));
        assert!(!is_bifrost_desktop_executable(Path::new(
            "/tmp/bifrost"
        )));
        assert!(!is_bifrost_desktop_executable(Path::new(
            "/tmp/not-bifrost-desktop"
        )));
    }

    #[test]
    fn desktop_shutdown_request_rejects_reused_service_pid() {
        assert_eq!(
            desktop_owner_executable(std::process::id(), Some(1)),
            None
        );
    }

    #[test]
    fn orphan_desktop_stop_requires_exact_live_runtime_identity() {
        let mut runtime = sample_runtime();
        runtime.pid = 4242;
        runtime.started_at_ms = Some(1_700_000_000_000);
        runtime.start_mode = runtime::RuntimeStartMode::Desktop;

        assert!(runtime_authorizes_orphan_desktop_stop(
            Some(&runtime),
            4242,
            runtime.started_at_ms,
            true,
            Some(1_700_000_000_500),
        ));

        for authorized in [
            runtime_authorizes_orphan_desktop_stop(
                Some(&runtime),
                4243,
                runtime.started_at_ms,
                true,
                Some(1_700_000_000_500),
            ),
            runtime_authorizes_orphan_desktop_stop(
                Some(&runtime),
                4242,
                Some(1_700_000_010_000),
                true,
                Some(1_700_000_000_500),
            ),
            runtime_authorizes_orphan_desktop_stop(
                Some(&runtime),
                4242,
                runtime.started_at_ms,
                false,
                Some(1_700_000_000_500),
            ),
            runtime_authorizes_orphan_desktop_stop(
                Some(&runtime),
                4242,
                runtime.started_at_ms,
                true,
                Some(1_700_000_010_000),
            ),
            runtime_authorizes_orphan_desktop_stop(
                None,
                4242,
                runtime.started_at_ms,
                true,
                Some(1_700_000_000_500),
            ),
        ] {
            assert!(!authorized);
        }

        runtime.start_mode = runtime::RuntimeStartMode::Daemon;
        assert!(!runtime_authorizes_orphan_desktop_stop(
            Some(&runtime),
            4242,
            runtime.started_at_ms,
            true,
            Some(1_700_000_000_500),
        ));

        runtime.start_mode = runtime::RuntimeStartMode::Desktop;
        runtime.started_at_ms = None;
        assert!(!runtime_authorizes_orphan_desktop_stop(
            Some(&runtime),
            4242,
            None,
            true,
            None,
        ));
    }

    #[test]
    fn orphan_desktop_stop_command_is_tray_scoped_and_desktop_authorized() {
        let mut command = Command::new("bifrost");
        configure_tray_stop_command(&mut command, "/tmp/bifrost-app-owned", true);

        assert_eq!(
            command.get_args().collect::<Vec<_>>(),
            vec![std::ffi::OsStr::new("stop")]
        );
        let env = command.get_envs().collect::<Vec<_>>();
        assert!(env.iter().any(|(name, value)| {
            *name == std::ffi::OsStr::new("BIFROST_DATA_DIR")
                && *value == Some(std::ffi::OsStr::new("/tmp/bifrost-app-owned"))
        }));
        assert!(env.iter().any(|(name, value)| {
            *name == std::ffi::OsStr::new("BIFROST_TRAY_INVOKED_STOP")
                && *value == Some(std::ffi::OsStr::new("1"))
        }));
        assert!(env.iter().any(|(name, value)| {
            *name == std::ffi::OsStr::new("BIFROST_DESKTOP_AUTHORIZED_STOP_INTERNAL")
                && *value == Some(std::ffi::OsStr::new("1"))
        }));
    }

    #[test]
    fn ordinary_tray_stop_command_does_not_gain_desktop_authorization() {
        let mut command = Command::new("bifrost");
        configure_tray_stop_command(&mut command, "/tmp/bifrost-cli-owned", false);

        assert!(command.get_envs().any(|(name, value)| {
            name == std::ffi::OsStr::new("BIFROST_DESKTOP_AUTHORIZED_STOP_INTERNAL")
                && value.is_none()
        }));
    }

    #[test]
    fn test_app_deep_link_for_route_uses_open_namespace() {
        assert_eq!(app_deep_link_for_route("/traffic"), "bifrost://open/traffic");
        assert_eq!(app_deep_link_for_route("rules"), "bifrost://open/rules");
    }

    #[test]
    fn test_load_system_proxy_state_treats_other_owner_as_unchecked() {
        let (admin_url, seen, handle) = spawn_test_http_server(vec![(
            "HTTP/1.1 200 OK",
            r#"{"supported":true,"enabled":true,"managed_by_bifrost":false}"#,
        )]);

        let status = load_system_proxy_state(&admin_url).expect("system proxy state");
        handle.join().unwrap();

        assert_eq!(
            status.state,
            menu::SystemProxyMenuState {
                known: true,
                supported: true,
                enabled: false,
            }
        );
        assert!(!status.needs_recheck);
        assert_eq!(
            *seen.lock().unwrap(),
            vec!["GET /_bifrost/api/proxy/system HTTP/1.1"]
        );
    }

    #[test]
    fn test_load_system_proxy_state_rechecks_configured_but_inactive() {
        let (admin_url, seen, handle) = spawn_test_http_server(vec![(
            "HTTP/1.1 200 OK",
            r#"{"supported":true,"enabled":false,"managed_by_bifrost":false,"configured_enabled":true}"#,
        )]);

        let status = load_system_proxy_state(&admin_url).expect("system proxy state");
        handle.join().unwrap();

        assert_eq!(
            status.state,
            menu::SystemProxyMenuState {
                known: true,
                supported: true,
                enabled: false,
            }
        );
        assert!(status.needs_recheck);
        assert_eq!(
            *seen.lock().unwrap(),
            vec!["GET /_bifrost/api/proxy/system HTTP/1.1"]
        );
    }

    #[test]
    fn test_system_proxy_snapshot_matches_desired_state_only_after_recheck_clears() {
        let rechecking = SystemProxyMenuSnapshot {
            state: menu::SystemProxyMenuState {
                known: true,
                supported: true,
                enabled: false,
            },
            needs_recheck: true,
        };
        assert!(!system_proxy_snapshot_matches_desired(&rechecking, false));

        let disabled = SystemProxyMenuSnapshot {
            state: menu::SystemProxyMenuState {
                known: true,
                supported: true,
                enabled: false,
            },
            needs_recheck: false,
        };
        assert!(system_proxy_snapshot_matches_desired(&disabled, false));
        assert!(!system_proxy_snapshot_matches_desired(&disabled, true));

        let enabled = SystemProxyMenuSnapshot {
            state: menu::SystemProxyMenuState {
                known: true,
                supported: true,
                enabled: true,
            },
            needs_recheck: false,
        };
        assert!(system_proxy_snapshot_matches_desired(&enabled, true));
    }

    #[test]
    fn test_active_rule_targets_match_desired_state() {
        let target = RuleTarget::Personal {
            name: "alpha".to_string(),
        };
        let group_target = RuleTarget::Group {
            group_name: "team".to_string(),
            name: "beta".to_string(),
        };
        let active = vec![target.clone()];

        assert!(active_rule_targets_match_desired(&active, &target, true));
        assert!(!active_rule_targets_match_desired(&active, &target, false));
        assert!(active_rule_targets_match_desired(&active, &group_target, false));
        assert!(!active_rule_targets_match_desired(
            &active,
            &group_target,
            true
        ));
    }

    #[cfg(target_os = "macos")]
    fn sample_dashboard_snapshot(runtime_label: &str) -> TrayDashboardSnapshot {
        TrayDashboardSnapshot {
            service_state: ServiceState::Running,
            runtime_label: runtime_label.to_string(),
            system_proxy_label: "System proxy Off".to_string(),
            cpu_percent: 23.0,
            cpu_logical_cores: Some(16),
            cpu_performance_cores: Some(12),
            cpu_efficiency_cores: Some(4),
            load_one: 0.0,
            load_five: 0.0,
            load_fifteen: 0.0,
            memory_used_bytes: 18 * 1024 * 1024 * 1024,
            memory_total_bytes: 32 * 1024 * 1024 * 1024,
            memory_pressure_percent: Some(14.0),
            memory_compressed_bytes: 1024 * 1024 * 1024,
            memory_cached_bytes: 4 * 1024 * 1024 * 1024,
            swap_used_bytes: Some(0),
            swap_total_bytes: Some(0),
            disk_used_percent: Some(40.0),
            disk_free_bytes: Some(500 * 1024 * 1024 * 1024),
            disk_total_bytes: Some(1_000 * 1024 * 1024 * 1024),
            disk_mount_label: Some("/".to_string()),
            disk_total_bytes_per_sec: Some(0),
            disk_read_bytes_per_sec: Some(0),
            disk_write_bytes_per_sec: Some(0),
            network_up_bytes_per_sec: Some(0),
            network_down_bytes_per_sec: Some(0),
            network_interface_label: Some("en0".to_string()),
        }
    }

    fn find_menu_item<'a>(entries: &'a [MenuEntry], id: &str) -> Option<&'a MenuItemDef> {
        entries.iter().find_map(|entry| match entry {
            MenuEntry::Item(item) if item.id == id => Some(item),
            MenuEntry::Submenu(submenu) => find_menu_item(&submenu.children, id),
            _ => None,
        })
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn test_menu_bar_stats_title_uses_running_system_stats_only() {
        let snapshot = MenuDataSnapshot {
            runtime: Some(sample_runtime()),
            custom_config: None,
            rules: Vec::new(),
            recent_rule_targets: Vec::new(),
            system_proxy: None,
            system_proxy_needs_recheck: false,
            tls_interception_known: true,
            tls_interception_enabled: false,
            pending_action: None,
            bin_available: true,
            update_available: None,
            system_stats: Some(SystemStatsMenuLines {
                system: "System: CPU 23% | Memory 18.0 GB / 32.0 GB | Disk 59%".to_string(),
                network: "Network: Up 1.5 MB/s | Down 512 KB/s".to_string(),
                menu_bar: "C20% | M55% | D55% | ↑1.5 M/s ↓512 K/s".to_string(),
            }),
            dashboard: None,
        };

        assert_eq!(
            menu_bar_stats_title(&snapshot, ServiceState::Running),
            Some("C20% | M55% | D55% | ↑1.5 M/s ↓512 K/s".to_string())
        );
        assert_eq!(menu_bar_stats_title(&snapshot, ServiceState::Stopped), None);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn test_menu_bar_stats_title_does_not_include_tls_state() {
        let snapshot = MenuDataSnapshot {
            runtime: Some(sample_runtime()),
            custom_config: None,
            rules: Vec::new(),
            recent_rule_targets: Vec::new(),
            system_proxy: None,
            system_proxy_needs_recheck: false,
            tls_interception_known: true,
            tls_interception_enabled: true,
            pending_action: None,
            bin_available: true,
            update_available: None,
            system_stats: Some(SystemStatsMenuLines {
                system: "System: CPU 23%".to_string(),
                network: "Network: Up 1.5 MB/s | Down 512 KB/s".to_string(),
                menu_bar: "C20% | M55%".to_string(),
            }),
            dashboard: None,
        };

        assert_eq!(
            menu_bar_stats_title(&snapshot, ServiceState::Running),
            Some("C20% | M55%".to_string())
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn test_menu_bar_stats_bitmap_is_compact_and_non_empty() {
        let bitmap =
            render_menu_bar_stats_bitmap("C20% | M55% | D55% | ↑1.5 M/s ↓512 K/s")
                .expect("bitmap");

        assert_eq!(bitmap.height, 36);
        assert!(bitmap.width <= 1400);
        assert!(bitmap
            .rgba
            .as_chunks::<4>()
            .0
            .iter()
            .any(|pixel| pixel[3] == 255));

        let icon_region_max_alpha = bitmap
            .rgba
            .as_chunks::<4>()
            .0
            .iter()
            .enumerate()
            .filter_map(|(idx, pixel)| {
                let x = idx as u32 % bitmap.width;
                let y = idx as u32 / bitmap.width;
                (x < 32 && y < bitmap.height).then_some(pixel[3])
            })
            .max()
            .unwrap_or(0);
        assert_eq!(icon_region_max_alpha, 255);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn test_menu_bar_stats_columns_align_value_and_label_rows() {
        let font = menu_bar_stats_font().expect("font");
        let rows = menu_bar_stats_rows("C20% | M55% | D55% | ↑1.5 M/s ↓512 K/s");
        let columns = menu_bar_stats_columns(font, &rows, 28.0, 9.5);

        assert_eq!(
            rows.values,
            vec!["C20%", "M55%", "D55%", "↑1.5 M/s ↓512 K/s"]
        );
        assert!(rows.labels.is_empty());
        assert_eq!(columns.len(), 4);
        assert!(columns.windows(2).all(|pair| pair[0].x < pair[1].x));
        assert_eq!(columns[0].value_font_px, 28.0);
        assert_eq!(columns[0].label_font_px, 9.5);
        assert_eq!(columns[3].value_font_px, 28.0);
        assert_eq!(columns[3].label_font_px, 28.0);
        assert!(columns.windows(2).all(|pair| {
            pair[1].x - (pair[0].x + pair[0].width)
                == MENU_BAR_STATS_SEPARATOR_GAP * 2 + MENU_BAR_STATS_SEPARATOR_WIDTH
        }));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn test_native_stats_view_is_default_on_with_explicit_opt_out() {
        assert!(native_stats_view_enabled_from_env(None));
        assert!(native_stats_view_enabled_from_env(Some("1")));
        assert!(native_stats_view_enabled_from_env(Some("true")));
        assert!(native_stats_view_enabled_from_env(Some("yes")));

        assert!(!native_stats_view_enabled_from_env(Some("0")));
        assert!(!native_stats_view_enabled_from_env(Some("false")));
        assert!(!native_stats_view_enabled_from_env(Some("no")));
        assert!(!native_stats_view_enabled_from_env(Some("off")));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn test_system_stats_config_watcher_keeps_previous_config_on_parse_error() {
        let temp = tempfile::tempdir().unwrap();
        std::fs::write(
            temp.path().join("config.toml"),
            "[tray]\nshow_system_stats = false\n",
        )
        .unwrap();
        let start = Instant::now();
        let mut watcher = TraySystemStatsConfigWatcher::new(temp.path(), start);

        let initial = watcher.current(start);
        assert!(!initial.enabled);

        std::fs::write(temp.path().join("config.toml"), "[tray\npartial").unwrap();
        let after_fallback = start + SYSTEM_STATS_CONFIG_FALLBACK_RELOAD_INTERVAL;
        let after_parse_error = watcher.current(after_fallback);

        assert!(!after_parse_error.enabled);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn test_native_menu_bar_stats_rows_convert_single_row_to_reference_layout() {
        let rows = native_menu_bar_stats_rows("C10% | M75% | D65% | ↑11.7 K/s ↓25.2 K/s");

        assert_eq!(
            rows.values,
            vec!["10%", "75%", "65%", "↑11.7 K/s"]
        );
        assert_eq!(
            rows.labels,
            vec!["CPU", "MEM", "SSD", "↓25.2 K/s"]
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn test_native_menu_bar_stats_rows_follow_each_tray_switch() {
        let snapshot = system_stats::SystemStatsSnapshot {
            cpu_percent: 10.0,
            memory_pressure_percent: None,
            memory_used_bytes: 16 * 1024 * 1024 * 1024,
            memory_compressed_bytes: 0,
            memory_cached_bytes: 0,
            memory_total_bytes: 32 * 1024 * 1024 * 1024,
            disk_used_percent: Some(65.0),
            network_down_bytes_per_sec: Some(2048),
            network_up_bytes_per_sec: Some(1024),
            ..system_stats::SystemStatsSnapshot::default()
        };

        let cases = [
            (
                bifrost_storage::TraySystemStatsItems {
                    cpu: false,
                    memory: true,
                    disk: true,
                    upload: true,
                    download: true,
                },
                vec!["50%", "65%", "↑1.0 K/s"],
                vec!["MEM", "SSD", "↓2.0 K/s"],
            ),
            (
                bifrost_storage::TraySystemStatsItems {
                    cpu: true,
                    memory: false,
                    disk: true,
                    upload: true,
                    download: true,
                },
                vec!["10%", "65%", "↑1.0 K/s"],
                vec!["CPU", "SSD", "↓2.0 K/s"],
            ),
            (
                bifrost_storage::TraySystemStatsItems {
                    cpu: true,
                    memory: true,
                    disk: false,
                    upload: true,
                    download: true,
                },
                vec!["10%", "50%", "↑1.0 K/s"],
                vec!["CPU", "MEM", "↓2.0 K/s"],
            ),
            (
                bifrost_storage::TraySystemStatsItems {
                    cpu: true,
                    memory: true,
                    disk: true,
                    upload: false,
                    download: true,
                },
                vec!["10%", "50%", "65%", ""],
                vec!["CPU", "MEM", "SSD", "↓2.0 K/s"],
            ),
            (
                bifrost_storage::TraySystemStatsItems {
                    cpu: true,
                    memory: true,
                    disk: true,
                    upload: true,
                    download: false,
                },
                vec!["10%", "50%", "65%", "↑1.0 K/s"],
                vec!["CPU", "MEM", "SSD", ""],
            ),
        ];

        for (items, expected_values, expected_labels) in cases {
            let lines = system_stats::menu_lines(&snapshot, &items);
            let rows = native_menu_bar_stats_rows(&lines.menu_bar);

            assert_eq!(rows.values, expected_values);
            assert_eq!(rows.labels, expected_labels);
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn test_native_network_column_uses_same_font_for_up_and_down_rows() {
        let font = menu_bar_stats_font().expect("font");
        let rows = native_menu_bar_stats_rows("C10% | M75% | D65% | ↑11.7 K/s ↓25.2 K/s");
        let columns = menu_bar_stats_columns(font, &rows, 24.0, 14.0);

        let network = columns.last().expect("network column");
        assert_eq!(network.value_font_px, 24.0);
        assert_eq!(network.label_font_px, 24.0);
        assert!(network.width >= measure_text_width(font, "↓999.9 M/s", 24.0));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn test_native_network_column_uses_fixed_slot_with_graphic_arrow() {
        let font = menu_bar_stats_font().expect("font");
        let actual_width = measure_menu_bar_stats_part_width(font, "↑11.7 K/s", 24.0);
        let text_width = measure_text_width(font, "11.7 K/s", 24.0);
        let stable_width = menu_bar_network_stable_width(font, 24.0);

        assert_eq!(
            actual_width,
            MENU_BAR_NETWORK_ARROW_WIDTH + MENU_BAR_NETWORK_ARROW_GAP + text_width
        );
        assert!(stable_width > actual_width);
        assert_eq!(menu_bar_network_text_without_arrow("↓25.2 K/s"), "25.2 K/s");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn test_native_stats_accessibility_label_reflects_status_item_content() {
        assert_eq!(
            native_stats_accessibility_label(Some("C10% | M50% | ↑1.0 K/s ↓2.0 K/s")),
            "Bifrost: C10% | M50% | ↑1.0 K/s ↓2.0 K/s"
        );
        assert_eq!(native_stats_accessibility_label(None), "Bifrost");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn test_native_menu_bar_stats_bitmap_uses_full_height_and_continuous_separators() {
        let bitmap = render_native_menu_bar_stats_bitmap(
            "C10% | M75% | D65% | ↑11.7 K/s ↓25.2 K/s",
        )
        .expect("native bitmap");

        assert_eq!(bitmap.height, 48);
        assert!(bitmap.width > 200);
        assert!(bitmap
            .rgba
            .as_chunks::<4>()
            .0
            .iter()
            .any(|pixel| pixel[3] == 255));

        let separator_x = (0..bitmap.width)
            .find(|x| {
                (5..=42).all(|y| {
                    let idx = ((y * bitmap.width + *x) * 4) as usize;
                    bitmap.rgba.get(idx + 3).copied().unwrap_or_default() >= 200
                })
            })
            .expect("continuous separator");
        assert!(separator_x > 0);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn test_native_menu_bar_stats_bitmap_reuses_same_size_buffer() {
        let bitmap = render_native_menu_bar_stats_bitmap(
            "C10% | M75% | D65% | ↑11.7 K/s ↓25.2 K/s",
        )
        .expect("native bitmap");
        let width = bitmap.width;
        let height = bitmap.height;
        let ptr = bitmap.rgba.as_ptr();
        let capacity = bitmap.rgba.capacity();

        let reused = render_native_menu_bar_status_bitmap_reusing(
            Some("C15% | M75% | D65% | ↑12.7 K/s ↓26.2 K/s"),
            Some(bitmap),
        )
        .expect("reused native bitmap");

        assert_eq!(reused.width, width);
        assert_eq!(reused.height, height);
        assert_eq!(reused.rgba.as_ptr(), ptr);
        assert_eq!(reused.rgba.capacity(), capacity);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn test_macos_menu_hides_system_stats_rows() {
        let snapshot = MenuDataSnapshot {
            runtime: Some(sample_runtime()),
            custom_config: None,
            rules: Vec::new(),
            recent_rule_targets: Vec::new(),
            system_proxy: None,
            system_proxy_needs_recheck: false,
            tls_interception_known: true,
            tls_interception_enabled: false,
            pending_action: None,
            bin_available: true,
            update_available: None,
            system_stats: Some(SystemStatsMenuLines {
                system: "System: CPU 23% | Memory 18.0 GB / 32.0 GB | Disk 59%".to_string(),
                network: "Network: Up 1.5 MB/s | Down 512 KB/s".to_string(),
                menu_bar: "C20% | M55% | D55% | ↑1.5 M/s ↓512 K/s".to_string(),
            }),
            dashboard: None,
        };

        let menu = build_menu_from_snapshot(
            &snapshot,
            ServiceState::Running,
            None,
            false,
            "/tmp/.bifrost",
            false,
        );

        assert!(find_menu_item(&menu, "_system_stats").is_none());
        assert!(find_menu_item(&menu, "_network_stats").is_none());
    }

    #[test]
    fn test_missing_runtime_file_uses_parent_process_fallback_for_menu() {
        let data_dir = std::env::temp_dir().join(format!(
            "bifrost-tray-runtime-fallback-{}",
            std::process::id()
        ));
        let args = TrayArgs {
            data_dir: data_dir.clone(),
            runtime_file: data_dir.join("missing-runtime.json"),
            parent_pid: std::process::id(),
            admin_url: Some("http://127.0.0.1:9900/_bifrost/".to_string()),
            port: Some(9900),
            bifrost_bin: Some(PathBuf::from("/tmp/bifrost")),
            start_args: Vec::new(),
        };

        let runtime = runtime_for_menu(&args).expect("parent process fallback runtime");
        assert_eq!(runtime.pid, std::process::id());
        assert_eq!(runtime.admin_url(), "http://127.0.0.1:9900/_bifrost/");

        let state = determine_state(Some(&runtime), args.parent_pid);
        assert_eq!(state, ServiceState::Running);
        let menu = menu::build_menu(
            Some(&runtime),
            state,
            None,
            false,
            None,
            data_dir.to_string_lossy().as_ref(),
            true,
            &[],
            &[],
            None,
            None,
            false,
            None,
        );
        let status = find_menu_item(&menu, "_status").expect("status item");
        assert_eq!(status.label, "Bifrost: Running on 127.0.0.1:9900");
    }

    #[test]
    fn test_running_menu_snapshot_uses_admin_url_fallback_when_runtime_is_missing() {
        let data_dir = std::env::temp_dir().join(format!(
            "bifrost-tray-running-fallback-{}",
            std::process::id()
        ));
        let args = TrayArgs {
            data_dir: data_dir.clone(),
            runtime_file: data_dir.join("missing-runtime.json"),
            parent_pid: 999_999,
            admin_url: Some("http://127.0.0.1:18898/_bifrost/".to_string()),
            port: Some(18898),
            bifrost_bin: Some(PathBuf::from("/tmp/bifrost")),
            start_args: Vec::new(),
        };

        let running = load_menu_data_snapshot(&args, ServiceState::Running, false, false);
        assert_eq!(
            running.runtime.as_ref().map(|runtime| runtime.port),
            Some(18898)
        );

        let disconnected =
            load_menu_data_snapshot(&args, ServiceState::Disconnected, false, false);
        assert!(disconnected.runtime.is_none());
    }

    #[test]
    fn test_pure_tray_icon_event_does_not_refresh_native_menu() {
        assert!(!should_refresh_native_menu(
            false, false, false, false, false, false
        ));
    }

    #[test]
    fn test_background_changes_request_native_menu_refresh() {
        assert!(should_refresh_native_menu(
            true, false, false, false, false, false
        ));
        assert!(should_refresh_native_menu(
            false, true, false, false, false, false
        ));
        assert!(should_refresh_native_menu(
            false, false, false, false, true, false
        ));
        assert!(should_refresh_native_menu(
            false, false, false, false, false, true
        ));
    }

    #[test]
    fn tray_exits_promptly_only_after_both_desktop_and_service_are_gone() {
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .arg("--list").stdout(std::process::Stdio::null()).spawn().unwrap();
        let owner = crate::process::owner::Owner::parse(&child.id().to_string()).unwrap();
        child.wait().unwrap();
        let mut idle = None;
        assert!(!should_exit_tray(&mut idle, STATE_STOPPED, OP_IDLE, None));
        assert!(!should_exit_tray(&mut idle, STATE_RUNNING, OP_IDLE, Some(owner)));
        assert!(!should_exit_tray(&mut idle, STATE_STOPPED, OP_STARTING, Some(owner)));
        assert!(should_exit_tray(&mut idle, STATE_DISCONNECTED, OP_IDLE, Some(owner)));
    }

    #[test]
    fn poll_after_owner_loss_removes_own_tray_marker_and_signals_quit() {
        let dir = tempfile::tempdir().unwrap();
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .arg("--list").stdout(std::process::Stdio::null()).spawn().unwrap();
        let owner = crate::process::owner::Owner::parse(&child.id().to_string()).unwrap();
        child.wait().unwrap();
        let args = TrayArgs {
            data_dir: dir.path().to_path_buf(),
            runtime_file: dir.path().join("runtime.json"),
            parent_pid: child.id(),
            admin_url: None,
            port: None,
            bifrost_bin: None,
            start_args: vec![],
        };
        let marker = dir.path().join("tray.pid");
        std::fs::write(&marker, std::process::id().to_string()).unwrap();
        let quit = AtomicBool::new(false);
        let snapshot = Arc::new(Mutex::new(load_menu_data_snapshot(
            &args, ServiceState::Disconnected, false, false,
        )));
        thread::scope(|scope| {
            let (done, rx) = std::sync::mpsc::channel();
            let worker_quit = &quit;
            scope.spawn(move || {
                poll_service_state(worker_quit, &AtomicU8::new(STATE_DISCONNECTED),
                    &AtomicU8::new(OP_IDLE), &AtomicU8::new(UPGRADE_PERCENT_NONE),
                    &AtomicBool::new(false), &snapshot, &AtomicU64::new(0), &args, Some(owner));
                let _ = done.send(());
            });
            if rx.recv_timeout(Duration::from_secs(8)).is_err() {
                quit.store(true, Ordering::Relaxed);
                panic!("tray did not exit after owner loss");
            }
        });
        assert!(quit.load(Ordering::Relaxed));
        assert!(!marker.exists());
    }

    #[test]
    fn test_service_idle_auto_exit_after_timeout_without_restart() {
        let start = Instant::now();
        let mut idle_since = None;

        assert!(!should_auto_exit_for_service_idle(
            &mut idle_since,
            STATE_STOPPED,
            OP_IDLE,
            start
        ));
        assert_eq!(idle_since, Some(start));
        assert!(!should_auto_exit_for_service_idle(
            &mut idle_since,
            STATE_STOPPED,
            OP_IDLE,
            start + SERVICE_IDLE_EXIT_TIMEOUT - Duration::from_secs(1)
        ));
        assert!(should_auto_exit_for_service_idle(
            &mut idle_since,
            STATE_STOPPED,
            OP_IDLE,
            start + SERVICE_IDLE_EXIT_TIMEOUT
        ));
    }

    #[test]
    fn test_service_idle_auto_exit_resets_after_running_or_starting() {
        let start = Instant::now();
        let mut idle_since = Some(start);

        assert!(!should_auto_exit_for_service_idle(
            &mut idle_since,
            STATE_RUNNING,
            OP_IDLE,
            start + Duration::from_secs(20)
        ));
        assert_eq!(idle_since, None);

        assert!(!should_auto_exit_for_service_idle(
            &mut idle_since,
            STATE_STOPPED,
            OP_STARTING,
            start + SERVICE_IDLE_EXIT_TIMEOUT + Duration::from_secs(1)
        ));
        assert_eq!(idle_since, None);

        let after_failed_start = start + SERVICE_IDLE_EXIT_TIMEOUT + Duration::from_secs(2);
        assert!(!should_auto_exit_for_service_idle(
            &mut idle_since,
            STATE_STOPPED,
            OP_START_FAILED,
            after_failed_start
        ));
        assert_eq!(idle_since, Some(after_failed_start));
    }

    #[test]
    fn test_tray_start_service_uses_detached_daemon() {
        let extra = vec![
            "--unsafe-ssl".to_string(),
            "--skip-cert-check".to_string(),
        ];

        let args = build_service_start_args(Some(18897), &extra);

        assert_eq!(
            args,
            vec![
                "start",
                "--daemon",
                "--no-tray",
                "--no-system-proxy",
                "-p",
                "18897",
                "--unsafe-ssl",
                "--skip-cert-check",
            ]
        );
    }

    #[test]
    fn test_tray_start_service_clears_inherited_external_worker_marker() {
        let mut command = Command::new("bifrost");
        command
            .env(EXTERNAL_CLI_WORKER_ENV, "leaked-worker-role")
            .env(crate::commands::start::DESKTOP_CORE_ENV, "1")
            .env(crate::commands::start::DESKTOP_STARTUP_SESSION_ENV, "sess");

        configure_service_start_environment(&mut command, ".bifrost-e2e-tray");

        let env = command.get_envs().collect::<Vec<_>>();
        assert!(env.iter().any(|(key, value)| {
            *key == std::ffi::OsStr::new(EXTERNAL_CLI_WORKER_ENV) && value.is_none()
        }));
        assert!(env.iter().any(|(key, value)| {
            *key == std::ffi::OsStr::new(crate::commands::start::DESKTOP_CORE_ENV)
                && value.is_none()
        }));
        assert!(env.iter().any(|(key, value)| {
            *key == std::ffi::OsStr::new(crate::commands::start::DESKTOP_STARTUP_SESSION_ENV)
                && value.is_none()
        }));
        assert!(env.iter().any(|(key, value)| {
            *key == std::ffi::OsStr::new("BIFROST_DATA_DIR")
                && value.is_some_and(|value| value == std::ffi::OsStr::new(".bifrost-e2e-tray"))
        }));
    }

    #[test]
    fn test_recent_tray_interaction_defers_structural_replacement() {
        assert!(!should_replace_native_menu(false, false, true, false, true));
        assert!(should_replace_native_menu(false, false, true, false, false));
        assert!(!should_replace_native_menu(false, false, false, false, false));
    }

    #[test]
    fn test_open_menu_forces_replacement_for_explicit_action_state_changes() {
        assert!(!should_force_replace_open_native_menu(
            true, false, false, false, false
        ));
        assert!(!should_force_replace_open_native_menu(
            false, true, false, false, false
        ));
        assert!(should_force_replace_open_native_menu(
            true, false, true, false, false
        ));
        assert!(should_force_replace_open_native_menu(
            true, false, false, true, false
        ));
        assert!(should_force_replace_open_native_menu(
            true, false, false, false, true
        ));
        assert!(should_force_replace_open_native_menu(
            true, true, false, false, false
        ));
    }

    #[cfg(unix)]
    #[test]
    fn test_monitor_start_child_returns_after_runtime_ready_without_waiting_for_daemon() {
        let temp = tempfile::tempdir().unwrap();
        let runtime_file = temp.path().join("runtime.json");
        let child = Command::new("sh")
            .arg("-c")
            .arg("sleep 2")
            .spawn()
            .expect("spawn sleeping child");
        fs::write(
            &runtime_file,
            format!(r#"{{"pid":{},"port":9900}}"#, child.id()),
        )
        .unwrap();

        let operation = Arc::new(AtomicU8::new(OP_STARTING));
        let reload_flag = Arc::new(AtomicBool::new(false));
        let started = Instant::now();

        assert!(monitor_start_child(
            child,
            runtime_file,
            operation.clone(),
            reload_flag.clone(),
            OP_START_FAILED,
        ));

        assert!(
            started.elapsed() < Duration::from_secs(1),
            "ready daemon child must not block the start action thread"
        );
        assert_eq!(operation.load(Ordering::Relaxed), OP_IDLE);
        assert!(reload_flag.load(Ordering::Relaxed));
    }

    #[test]
    fn test_upgrade_operation_status_and_busy() {
        assert_eq!(
            operation_status_label(OP_UPGRADING),
            Some("Bifrost: Updating…")
        );
        assert_eq!(
            operation_status_label(OP_UPGRADE_FAILED),
            Some("Bifrost: Update failed - open logs")
        );
        assert!(operation_busy(OP_UPGRADING));
        assert!(!operation_busy(OP_UPGRADE_FAILED));
    }

    #[test]
    fn test_upgrade_status_label_includes_percent_only_while_downloading() {
        assert_eq!(
            upgrade_status_label(OP_UPGRADING, 42),
            Some("Bifrost: Updating… 42%".to_string())
        );
        // No percent available -> fall back to static label.
        assert_eq!(upgrade_status_label(OP_UPGRADING, UPGRADE_PERCENT_NONE), None);
        // Not an upgrade -> no dynamic label.
        assert_eq!(upgrade_status_label(OP_STARTING, 42), None);
    }

    #[test]
    fn test_tray_update_cache_missing_or_stale_requires_fetch() {
        let dir = tempfile::tempdir().unwrap();

        assert!(should_fetch_update_cache(dir.path()));

        let fresh_cache = bifrost_core::version_check::VersionCache {
            latest_version: "999.0.0".to_string(),
            release_highlights: vec!["fresh".to_string()],
            checked_at: chrono::Utc::now(),
        };
        assert!(write_version_cache(dir.path(), &fresh_cache));
        assert!(!should_fetch_update_cache(dir.path()));

        let stale_cache = bifrost_core::version_check::VersionCache {
            checked_at: chrono::Utc::now()
                - chrono::Duration::seconds(TRAY_UPDATE_CACHE_MAX_AGE_SECS + 1),
            ..fresh_cache
        };
        assert!(write_version_cache(dir.path(), &stale_cache));
        assert!(should_fetch_update_cache(dir.path()));
    }

    #[test]
    fn test_detect_update_available_uses_tray_cache_without_network() {
        let dir = tempfile::tempdir().unwrap();
        let cache = bifrost_core::version_check::VersionCache {
            latest_version: "999.0.0".to_string(),
            release_highlights: vec!["background check".to_string()],
            checked_at: chrono::Utc::now(),
        };
        assert!(write_version_cache(dir.path(), &cache));

        assert_eq!(
            detect_update_available(dir.path()),
            Some("999.0.0".to_string())
        );

        let old_cache = bifrost_core::version_check::VersionCache {
            latest_version: "0.0.0".to_string(),
            release_highlights: Vec::new(),
            checked_at: chrono::Utc::now(),
        };
        assert!(write_version_cache(dir.path(), &old_cache));
        assert_eq!(detect_update_available(dir.path()), None);
    }

    #[test]
    fn test_explicit_reload_and_user_action_replace_native_menu() {
        assert!(should_replace_native_menu(false, false, true, false, false));
        assert!(should_replace_native_menu(false, false, false, true, false));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn test_native_menu_open_state_tracks_open_close_generation() {
        let state = NativeMenuOpenState::default();
        assert!(!state.open.load(Ordering::Relaxed));
        assert_eq!(state.generation.load(Ordering::Relaxed), 0);

        state.mark_open();
        assert!(state.open.load(Ordering::Relaxed));
        assert_eq!(state.generation.load(Ordering::Relaxed), 1);

        state.mark_closed();
        assert!(!state.open.load(Ordering::Relaxed));
        assert_eq!(state.generation.load(Ordering::Relaxed), 2);
    }

    #[cfg(unix)]
    #[test]
    fn test_spawn_self_update_detaches_and_strips_worker_env() {
        let temp = tempfile::tempdir().unwrap();
        let ok_bin = temp.path().join("fake-bifrost");
        std::fs::write(&ok_bin, "#!/bin/sh\nexit 0\n").unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&ok_bin, std::fs::Permissions::from_mode(0o755)).unwrap();

        assert!(spawn_self_update(
            &ok_bin,
            &temp.path().to_string_lossy(),
            "0.0.215"
        ));
        assert!(!spawn_self_update(
            &temp.path().join("missing-bifrost"),
            &temp.path().to_string_lossy(),
            "0.0.215"
        ));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn test_dashboard_refresh_only_while_menu_is_open() {
        assert!(should_refresh_dashboard(false, true, false, false));
        assert!(!should_refresh_dashboard(false, true, false, true));
        assert!(!should_refresh_dashboard(false, false, true, true));
        assert!(should_refresh_dashboard(true, true, false, true));
        assert!(should_refresh_dashboard(true, false, true, true));
        assert!(!should_refresh_dashboard(true, false, false, true));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn test_native_menu_bar_stats_keeps_same_size_for_live_value_refresh() {
        let before =
            render_native_menu_bar_stats_bitmap("C75% | M71% | D90% | ↑44.3 K/s ↓188 K/s")
                .expect("before bitmap");
        let after =
            render_native_menu_bar_stats_bitmap("C79% | M32% | D92% | ↑44.3 K/s ↓187.8 K/s")
                .expect("after bitmap");

        assert_eq!(before.width, after.width);
        assert_eq!(before.height, after.height);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn test_system_stats_update_can_preserve_dashboard_snapshot() {
        let original_dashboard = sample_dashboard_snapshot("127.0.0.1:8800");
        let replacement_dashboard = sample_dashboard_snapshot("127.0.0.1:18890");
        let mut snapshot = MenuDataSnapshot {
            runtime: Some(sample_runtime()),
            custom_config: None,
            rules: Vec::new(),
            recent_rule_targets: Vec::new(),
            system_proxy: None,
            system_proxy_needs_recheck: false,
            tls_interception_known: true,
            tls_interception_enabled: false,
            pending_action: None,
            bin_available: true,
            update_available: None,
            system_stats: Some(SystemStatsMenuLines {
                system: "System: CPU 20%".to_string(),
                network: "Network: Up 0 B/s | Down 0 B/s".to_string(),
                menu_bar: "C20%".to_string(),
            }),
            dashboard: Some(original_dashboard.clone()),
        };

        let current_lines = snapshot.system_stats.clone();
        assert!(!apply_system_stats_snapshot_update(
            &mut snapshot,
            current_lines,
            DashboardSnapshotUpdate::Preserve,
        ));
        assert_eq!(snapshot.dashboard, Some(original_dashboard.clone()));

        assert!(!apply_system_stats_snapshot_update(
            &mut snapshot,
            Some(SystemStatsMenuLines {
                system: "System: CPU 21%".to_string(),
                network: "Network: Up 0 B/s | Down 0 B/s".to_string(),
                menu_bar: "C20%".to_string(),
            }),
            DashboardSnapshotUpdate::Preserve,
        ));
        assert_eq!(snapshot.dashboard, Some(original_dashboard));

        assert!(apply_system_stats_snapshot_update(
            &mut snapshot,
            Some(SystemStatsMenuLines {
                system: "System: CPU 25%".to_string(),
                network: "Network: Up 0 B/s | Down 0 B/s".to_string(),
                menu_bar: "C25%".to_string(),
            }),
            DashboardSnapshotUpdate::Preserve,
        ));

        let current_lines = snapshot.system_stats.clone();
        assert!(apply_system_stats_snapshot_update(
            &mut snapshot,
            current_lines,
            DashboardSnapshotUpdate::Set(Some(Box::new(replacement_dashboard.clone()))),
        ));
        assert_eq!(snapshot.dashboard, Some(replacement_dashboard));
    }

    #[test]
    fn test_same_shape_native_menu_can_refresh_items_in_place() {
        let rt = sample_runtime();
        let initial = menu::build_menu(
            Some(&rt),
            ServiceState::Running,
            None,
            false,
            None,
            "/tmp/.bifrost",
            true,
            &[],
            &[],
            None,
            None,
            false,
            None,
        );

        let busy = menu::build_menu(
            Some(&rt),
            ServiceState::Running,
            Some("Bifrost: Starting..."),
            true,
            None,
            "/tmp/.bifrost",
            true,
            &[],
            &[],
            None,
            None,
            false,
            None,
        );

        assert_eq!(menu_shape(&initial), menu_shape(&busy));
    }

    #[test]
    fn test_changed_shape_native_menu_requires_replacement() {
        let rt = sample_runtime();
        let initial = menu::build_menu(
            Some(&rt),
            ServiceState::Running,
            None,
            false,
            None,
            "/tmp/.bifrost",
            true,
            &[],
            &[],
            None,
            None,
            false,
            None,
        );
        let next = menu::build_menu(
            Some(&rt),
            ServiceState::Running,
            None,
            false,
            None,
            "/tmp/.bifrost",
            true,
            &[menu::TrayRule {
                target: RuleTarget::Personal {
                    name: "alpha".to_string(),
                },
                enabled: true,
                sort_order: 0,
                managed_group: false,
            }],
            &[],
            None,
            None,
            false,
            None,
        );

        assert_ne!(menu_shape(&initial), menu_shape(&next));
    }

    #[test]
    fn test_quick_menu_snapshot_does_not_wait_for_slow_admin_api() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let admin_url = format!("http://{}/_bifrost/", listener.local_addr().unwrap());
        let data_dir = std::env::temp_dir().join(format!(
            "bifrost-tray-nonblocking-menu-{}",
            std::process::id()
        ));
        let args = TrayArgs {
            data_dir: data_dir.clone(),
            runtime_file: data_dir.join("missing-runtime.json"),
            parent_pid: std::process::id(),
            admin_url: Some(admin_url),
            port: Some(listener.local_addr().unwrap().port()),
            bifrost_bin: Some(PathBuf::from("/tmp/bifrost")),
            start_args: Vec::new(),
        };

        let started = Instant::now();
        let snapshot = load_menu_data_snapshot(&args, ServiceState::Running, false, false);
        let elapsed = started.elapsed();

        assert!(
            elapsed < Duration::from_millis(100),
            "quick menu snapshot must not wait for admin API; elapsed={elapsed:?}"
        );
        assert!(snapshot.runtime.is_some());
        assert!(snapshot.rules.is_empty());
        assert!(snapshot.system_proxy.is_none());

        let menu = build_menu_from_snapshot(
            &snapshot,
            ServiceState::Running,
            None,
            false,
            data_dir.to_string_lossy().as_ref(),
            false,
        );
        let status = find_menu_item(&menu, "_status").expect("status item");
        assert!(status.label.starts_with("Bifrost: Running on 127.0.0.1:"));
        let toggle = find_menu_item(&menu, "toggle_system_proxy").unwrap();
        assert_eq!(toggle.label, "System Proxy");
        assert!(!toggle.enabled);
        assert!(!toggle.checked);
    }

    #[test]
    fn test_initial_menu_snapshot_loads_rules_and_system_proxy_from_admin_api() {
        let (admin_url, seen, handle) = spawn_test_http_server(vec![
            (
                "HTTP/1.1 200 OK",
                r#"[{"name":"alpha","rule_name":"alpha","group_name":null,"group_id":null}]"#,
            ),
            ("HTTP/1.1 200 OK", r#"{"code":0,"data":{"list":[]}}"#),
            (
                "HTTP/1.1 200 OK",
                r#"{"total":1,"rules":[{"name":"alpha","rule_count":1,"group_id":null,"group_name":null}],"variable_conflicts":[],"merged_content":""}"#,
            ),
            (
                "HTTP/1.1 200 OK",
                r#"{"supported":true,"enabled":true,"managed_by_bifrost":true}"#,
            ),
            ("HTTP/1.1 200 OK", r#"{"enable_tls_interception":true}"#),
        ]);
        let data_dir = std::env::temp_dir().join(format!(
            "bifrost-tray-initial-full-admin-snapshot-{}",
            std::process::id()
        ));
        let args = TrayArgs {
            data_dir: data_dir.clone(),
            runtime_file: data_dir.join("missing-runtime.json"),
            parent_pid: std::process::id(),
            admin_url: Some(admin_url),
            port: None,
            bifrost_bin: Some(PathBuf::from("/tmp/bifrost")),
            start_args: Vec::new(),
        };

        let snapshot = load_menu_data_snapshot(&args, ServiceState::Running, true, true);
        handle.join().unwrap();

        assert_eq!(snapshot.rules.len(), 1);
        assert_eq!(
            snapshot.rules[0].target,
            RuleTarget::Personal {
                name: "alpha".to_string(),
            }
        );
        assert!(snapshot.rules[0].enabled);
        assert_eq!(
            snapshot.system_proxy,
            Some(menu::SystemProxyMenuState {
                known: true,
                supported: true,
                enabled: true,
            })
        );
        assert!(snapshot.tls_interception_enabled);
        let menu = build_menu_from_snapshot(
            &snapshot,
            ServiceState::Running,
            None,
            false,
            data_dir.to_string_lossy().as_ref(),
            false,
        );
        let labels = menu
            .iter()
            .map(|entry| match entry {
                menu::MenuEntry::Item(item) => item.label.as_str(),
                menu::MenuEntry::Submenu(submenu) => submenu.label.as_str(),
            })
            .collect::<Vec<_>>();
        let system_proxy_index = labels
            .iter()
            .position(|label| *label == "System Proxy")
            .expect("system proxy row");
        assert_eq!(
            labels.get(system_proxy_index + 1),
            Some(&"TLS Interception: On")
        );
        let tls_toggle = find_menu_item(&menu, "toggle_tls_interception").unwrap();
        assert!(tls_toggle.enabled);
        assert!(tls_toggle.checked);
        match &tls_toggle.action {
            menu::MenuItemAction::SetTlsInterception { url, enabled } => {
                assert!(url.ends_with("/_bifrost/api/config/tls"));
                assert!(!enabled);
            }
            other => panic!("unexpected TLS action: {other:?}"),
        }
        assert_eq!(
            *seen.lock().unwrap(),
            vec![
                "GET /_bifrost/api/rules/reference-candidates HTTP/1.1",
                "GET /_bifrost/api/group HTTP/1.1",
                "GET /_bifrost/api/rules/active-summary HTTP/1.1",
                "GET /_bifrost/api/proxy/system HTTP/1.1",
                "GET /_bifrost/api/config/tls HTTP/1.1",
            ]
        );
    }

    #[test]
    fn test_background_menu_refresh_preserves_system_proxy_cache() {
        let data_dir = std::env::temp_dir().join(format!(
            "bifrost-tray-system-proxy-cache-{}",
            std::process::id()
        ));
        let args = TrayArgs {
            data_dir: data_dir.clone(),
            runtime_file: data_dir.join("missing-runtime.json"),
            parent_pid: std::process::id(),
            admin_url: Some("http://127.0.0.1:65535/_bifrost/".to_string()),
            port: Some(65535),
            bifrost_bin: Some(PathBuf::from("/tmp/bifrost")),
            start_args: Vec::new(),
        };
        let cached = menu::SystemProxyMenuState {
            known: true,
            supported: true,
            enabled: true,
        };
        let snapshot = MenuDataSnapshot {
            runtime: runtime_for_menu(&args),
            custom_config: None,
            rules: Vec::new(),
            recent_rule_targets: Vec::new(),
            system_proxy: Some(cached.clone()),
            system_proxy_needs_recheck: false,
            tls_interception_known: true,
            tls_interception_enabled: false,
            pending_action: None,
            bin_available: true,
            update_available: None,
            #[cfg(target_os = "macos")]
            system_stats: None,
            #[cfg(target_os = "macos")]
            dashboard: None,
        };
        let menu_data = Arc::new(Mutex::new(snapshot));
        let generation = AtomicU64::new(0);

        refresh_menu_data_snapshot(
            &args,
            ServiceState::Running,
            &menu_data,
            &generation,
            false,
        );

        let snapshot = clone_menu_data_snapshot(&menu_data);
        assert_eq!(snapshot.system_proxy, Some(cached));
    }

    #[test]
    fn test_tls_pending_action_updates_menu_snapshot_without_badge_title() {
        let snapshot = MenuDataSnapshot {
            runtime: Some(sample_runtime()),
            custom_config: None,
            rules: Vec::new(),
            recent_rule_targets: Vec::new(),
            system_proxy: None,
            system_proxy_needs_recheck: false,
            tls_interception_known: true,
            tls_interception_enabled: false,
            pending_action: None,
            bin_available: true,
            update_available: None,
            #[cfg(target_os = "macos")]
            system_stats: Some(SystemStatsMenuLines {
                system: "System: CPU 23%".to_string(),
                network: "Network: Up 1.5 MB/s | Down 512 KB/s".to_string(),
                menu_bar: "C20% | M55%".to_string(),
            }),
            #[cfg(target_os = "macos")]
            dashboard: None,
        };
        let menu_data = Arc::new(Mutex::new(snapshot));
        let generation = AtomicU64::new(0);

        assert!(set_pending_menu_action(
            &menu_data,
            &generation,
            menu::PendingMenuAction::TlsInterception { enabled: true },
        ));

        let snapshot = clone_menu_data_snapshot(&menu_data);
        assert!(snapshot.tls_interception_known);
        assert!(snapshot.tls_interception_enabled);
        assert_eq!(generation.load(Ordering::Relaxed), 1);
        #[cfg(target_os = "macos")]
        assert_eq!(
            menu_bar_stats_title(&snapshot, ServiceState::Running),
            Some("C20% | M55%".to_string())
        );
    }

    #[test]
    fn test_background_menu_refresh_loads_missing_system_proxy_cache_once() {
        let (admin_url, seen, handle) = spawn_test_http_server(vec![
            ("HTTP/1.1 200 OK", r#"[]"#),
            ("HTTP/1.1 200 OK", r#"{"code":0,"data":{"list":[]}}"#),
            (
                "HTTP/1.1 200 OK",
                r#"{"total":0,"rules":[],"variable_conflicts":[],"merged_content":""}"#,
            ),
            (
                "HTTP/1.1 200 OK",
                r#"{"supported":true,"enabled":true,"managed_by_bifrost":true}"#,
            ),
            ("HTTP/1.1 200 OK", r#"{"enable_tls_interception":false}"#),
        ]);
        let data_dir = std::env::temp_dir().join(format!(
            "bifrost-tray-system-proxy-fill-cache-{}",
            std::process::id()
        ));
        let args = TrayArgs {
            data_dir: data_dir.clone(),
            runtime_file: data_dir.join("missing-runtime.json"),
            parent_pid: std::process::id(),
            admin_url: Some(admin_url),
            port: None,
            bifrost_bin: Some(PathBuf::from("/tmp/bifrost")),
            start_args: Vec::new(),
        };
        let snapshot = MenuDataSnapshot {
            runtime: runtime_for_menu(&args),
            custom_config: None,
            rules: Vec::new(),
            recent_rule_targets: Vec::new(),
            system_proxy: None,
            system_proxy_needs_recheck: false,
            tls_interception_known: true,
            tls_interception_enabled: false,
            pending_action: None,
            bin_available: true,
            update_available: None,
            #[cfg(target_os = "macos")]
            system_stats: None,
            #[cfg(target_os = "macos")]
            dashboard: None,
        };
        let menu_data = Arc::new(Mutex::new(snapshot));
        let generation = AtomicU64::new(0);

        assert!(refresh_menu_data_snapshot(
            &args,
            ServiceState::Running,
            &menu_data,
            &generation,
            false,
        ));
        handle.join().unwrap();

        let snapshot = clone_menu_data_snapshot(&menu_data);
        assert_eq!(
            snapshot.system_proxy,
            Some(menu::SystemProxyMenuState {
                known: true,
                supported: true,
                enabled: true,
            })
        );
        assert_eq!(
            *seen.lock().unwrap(),
            vec![
                "GET /_bifrost/api/rules/reference-candidates HTTP/1.1",
                "GET /_bifrost/api/group HTTP/1.1",
                "GET /_bifrost/api/rules/active-summary HTTP/1.1",
                "GET /_bifrost/api/proxy/system HTTP/1.1",
                "GET /_bifrost/api/config/tls HTTP/1.1",
            ]
        );

        let menu = build_menu_from_snapshot(
            &snapshot,
            ServiceState::Running,
            None,
            false,
            data_dir.to_string_lossy().as_ref(),
            false,
        );
        let toggle = find_menu_item(&menu, "toggle_system_proxy").unwrap();
        assert_eq!(toggle.label, "System Proxy");
        assert!(toggle.enabled);
        assert!(toggle.checked);
    }

    #[test]
    fn test_background_menu_refresh_rechecks_configured_inactive_system_proxy_cache() {
        let (admin_url, seen, handle) = spawn_test_http_server(vec![
            ("HTTP/1.1 200 OK", r#"[]"#),
            ("HTTP/1.1 200 OK", r#"{"code":0,"data":{"list":[]}}"#),
            (
                "HTTP/1.1 200 OK",
                r#"{"total":0,"rules":[],"variable_conflicts":[],"merged_content":""}"#,
            ),
            (
                "HTTP/1.1 200 OK",
                r#"{"supported":true,"enabled":true,"managed_by_bifrost":true,"configured_enabled":true}"#,
            ),
            ("HTTP/1.1 200 OK", r#"{"enable_tls_interception":false}"#),
        ]);
        let data_dir = std::env::temp_dir().join(format!(
            "bifrost-tray-system-proxy-recheck-cache-{}",
            std::process::id()
        ));
        let args = TrayArgs {
            data_dir: data_dir.clone(),
            runtime_file: data_dir.join("missing-runtime.json"),
            parent_pid: std::process::id(),
            admin_url: Some(admin_url),
            port: None,
            bifrost_bin: Some(PathBuf::from("/tmp/bifrost")),
            start_args: Vec::new(),
        };
        let snapshot = MenuDataSnapshot {
            runtime: runtime_for_menu(&args),
            custom_config: None,
            rules: Vec::new(),
            recent_rule_targets: Vec::new(),
            system_proxy: Some(menu::SystemProxyMenuState {
                known: true,
                supported: true,
                enabled: false,
            }),
            system_proxy_needs_recheck: true,
            tls_interception_known: true,
            tls_interception_enabled: false,
            pending_action: None,
            bin_available: true,
            update_available: None,
            #[cfg(target_os = "macos")]
            system_stats: None,
            #[cfg(target_os = "macos")]
            dashboard: None,
        };
        let menu_data = Arc::new(Mutex::new(snapshot));
        let generation = AtomicU64::new(0);

        assert!(refresh_menu_data_snapshot(
            &args,
            ServiceState::Running,
            &menu_data,
            &generation,
            false,
        ));
        handle.join().unwrap();

        let snapshot = clone_menu_data_snapshot(&menu_data);
        assert_eq!(
            snapshot.system_proxy,
            Some(menu::SystemProxyMenuState {
                known: true,
                supported: true,
                enabled: true,
            })
        );
        assert!(!snapshot.system_proxy_needs_recheck);
        assert_eq!(
            *seen.lock().unwrap(),
            vec![
                "GET /_bifrost/api/rules/reference-candidates HTTP/1.1",
                "GET /_bifrost/api/group HTTP/1.1",
                "GET /_bifrost/api/rules/active-summary HTTP/1.1",
                "GET /_bifrost/api/proxy/system HTTP/1.1",
                "GET /_bifrost/api/config/tls HTTP/1.1",
            ]
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn test_native_menu_lifecycle_hook_tracks_open_close() {
        struct CountingLifecycle {
            open_count: std::sync::atomic::AtomicUsize,
            close_count: std::sync::atomic::AtomicUsize,
        }

        impl NativeStatsMenuLifecycle for CountingLifecycle {
            fn menu_will_open(&self) {
                self.open_count.fetch_add(1, Ordering::Relaxed);
            }

            fn menu_did_close(&self) {
                self.close_count.fetch_add(1, Ordering::Relaxed);
            }
        }

        let hook = CountingLifecycle {
            open_count: std::sync::atomic::AtomicUsize::new(0),
            close_count: std::sync::atomic::AtomicUsize::new(0),
        };
        hook.menu_will_open();
        hook.menu_did_close();
        assert_eq!(hook.open_count.load(Ordering::Relaxed), 1);
        assert_eq!(hook.close_count.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn test_rule_toggle_url_for_personal_rule() {
        let target = RuleTarget::Personal {
            name: "qa rule".to_string(),
        };
        let url = rule_toggle_url("http://127.0.0.1:8800/_bifrost/", &target, true);
        assert_eq!(
            url,
            "http://127.0.0.1:8800/_bifrost/api/rules/qa%20rule/enable"
        );
    }

    #[test]
    fn test_rule_toggle_url_for_group_rule() {
        let target = RuleTarget::Group {
            group_name: "Team A".to_string(),
            name: "shared/rule".to_string(),
        };
        let url = rule_toggle_url("http://127.0.0.1:8800/_bifrost/", &target, false);
        assert_eq!(
            url,
            "http://127.0.0.1:8800/_bifrost/api/group-rules/Team%20A/shared%2Frule/disable"
        );
    }

    #[test]
    fn test_load_rules_from_admin_marks_active_personal_and_group_rules() {
        let (admin_url, seen, handle) = spawn_test_http_server(vec![
            (
                "HTTP/1.1 200 OK",
                r#"[
                    {"name":"alpha","rule_name":"alpha","group_name":null,"group_id":null},
                    {"name":"stale/group","rule_name":"stale","group_name":"Stale Local","group_id":"grp-stale"}
                ]"#,
            ),
            (
                "HTTP/1.1 200 OK",
                r#"{"code":0,"data":{"list":[{"id":"grp-a","name":"Team A","visibility":0,"level":2},{"id":"grp-master","name":"next-agent","visibility":0,"level":1},{"id":"grp-public","name":"Public","visibility":1,"level":null}]}}"#,
            ),
            (
                "HTTP/1.1 200 OK",
                r#"{"total":2,"rules":[{"name":"shared","rule_count":1,"group_id":"grp-a","group_name":"Team A"},{"name":"NextOncall双前端本地开发","rule_count":1,"group_id":"grp-master","group_name":"next-agent"}],"variable_conflicts":[],"merged_content":""}"#,
            ),
            (
                "HTTP/1.1 200 OK",
                r#"{"group_id":"grp-a","group_name":"Team A","writable":true,"rules":[{"name":"shared","enabled":true,"sort_order":2,"rule_count":1,"created_at":"","updated_at":"","remote_env_id":null,"remote_user_id":null}]}"#,
            ),
            (
                "HTTP/1.1 200 OK",
                r#"{"group_id":"grp-master","group_name":"next-agent","writable":true,"rules":[{"name":"NextOncall双前端本地开发","enabled":false,"sort_order":1,"rule_count":1,"created_at":"","updated_at":"","remote_env_id":null,"remote_user_id":null}]}"#,
            ),
        ]);

        let rules = load_rules_from_admin(&admin_url);
        handle.join().unwrap();

        assert_eq!(
            *seen.lock().unwrap(),
            vec![
                "GET /_bifrost/api/rules/reference-candidates HTTP/1.1",
                "GET /_bifrost/api/group HTTP/1.1",
                "GET /_bifrost/api/rules/active-summary HTTP/1.1",
                "GET /_bifrost/api/group-rules/grp-a HTTP/1.1",
                "GET /_bifrost/api/group-rules/grp-master HTTP/1.1",
            ]
        );
        assert_eq!(rules.len(), 4);
        let personal = rules
            .iter()
            .find(|rule| {
                rule.target
                    == RuleTarget::Personal {
                        name: "alpha".to_string(),
                    }
            })
            .unwrap();
        assert!(!personal.enabled);
        let group = rules
            .iter()
            .find(|rule| {
                rule.target
                    == RuleTarget::Group {
                        group_name: "Team A".to_string(),
                        name: "shared".to_string(),
                    }
            })
            .unwrap();
        assert!(group.enabled);
        assert!(group.managed_group);

        let master_group = rules
            .iter()
            .find(|rule| {
                rule.target
                    == RuleTarget::Group {
                        group_name: "next-agent".to_string(),
                        name: "NextOncall双前端本地开发".to_string(),
                    }
            })
            .unwrap();
        assert!(master_group.enabled);
        assert!(master_group.managed_group);

        let hidden_local_group = rules
            .iter()
            .find(|rule| {
                rule.target
                    == RuleTarget::Group {
                        group_name: "Stale Local".to_string(),
                        name: "stale".to_string(),
                    }
            })
            .unwrap();
        assert!(!hidden_local_group.enabled);
        assert!(!hidden_local_group.managed_group);

        let runtime = RuntimeInfo {
            pid: 1234,
            port: 8800,
            socks5_port: None,
            host: Some("127.0.0.1".to_string()),
            started_at_ms: None,
            start_mode: runtime::RuntimeStartMode::Unknown,
            binary_path: None,
        };
        let menu = menu::build_menu(
            Some(&runtime),
            ServiceState::Running,
            None,
            false,
            None,
            "/tmp/.bifrost",
            true,
            &rules,
            &[],
            None,
            None,
            false,
            None,
        );
        let rules_menu = menu.iter().find_map(|entry| match entry {
            menu::MenuEntry::Submenu(submenu) if submenu.id == "rules_switcher" => Some(submenu),
            _ => None,
        });
        let rules_menu = rules_menu.unwrap();
        assert!(rules_menu.children.iter().any(|entry| matches!(
            entry,
            menu::MenuEntry::Item(item) if item.id == "rules_more"
        )));
        assert!(!rules_menu.children.iter().any(|entry| matches!(
            entry,
            menu::MenuEntry::Submenu(submenu) if submenu.label == "Stale Local"
        )));

        assert!(!rules.iter().any(|rule| {
            rule.target
                == RuleTarget::Group {
                    group_name: "Public".to_string(),
                    name: "public-shared".to_string(),
                }
        }));
    }

    #[test]
    fn test_toggle_single_rule_calls_admin_api_for_disable_then_enable() {
        let (admin_url, seen, handle) = spawn_test_http_server(vec![
            ("HTTP/1.1 200 OK", r#"{"success":true}"#),
            ("HTTP/1.1 200 OK", r#"{"success":true}"#),
        ]);
        let target = RuleTarget::Personal {
            name: "beta".to_string(),
        };
        let enabled_targets = vec![
            RuleTarget::Personal {
                name: "alpha".to_string(),
            },
        ];

        assert!(toggle_single_rule(
            &admin_url,
            &target,
            &enabled_targets,
            false
        ));
        handle.join().unwrap();

        assert_eq!(
            *seen.lock().unwrap(),
            vec![
                "PUT /_bifrost/api/rules/alpha/disable HTTP/1.1",
                "PUT /_bifrost/api/rules/beta/enable HTTP/1.1",
            ]
        );
    }

    #[test]
    fn test_toggle_enabled_rule_calls_admin_api_for_disable_only() {
        let (admin_url, seen, handle) =
            spawn_test_http_server(vec![("HTTP/1.1 200 OK", r#"{"success":true}"#)]);
        let target = RuleTarget::Personal {
            name: "beta".to_string(),
        };
        let enabled_targets = vec![
            RuleTarget::Personal {
                name: "alpha".to_string(),
            },
            target.clone(),
        ];

        assert!(toggle_single_rule(
            &admin_url,
            &target,
            &enabled_targets,
            true
        ));
        handle.join().unwrap();

        assert_eq!(
            *seen.lock().unwrap(),
            vec!["PUT /_bifrost/api/rules/beta/disable HTTP/1.1"]
        );
    }

    #[test]
    fn test_record_recent_rule_target_persists_mru_limited_to_five() {
        let dir = tempfile::tempdir().unwrap();
        let targets = [
            RuleTarget::Personal {
                name: "one".to_string(),
            },
            RuleTarget::Personal {
                name: "two".to_string(),
            },
            RuleTarget::Group {
                group_name: "Team".to_string(),
                name: "three".to_string(),
            },
            RuleTarget::Personal {
                name: "four".to_string(),
            },
            RuleTarget::Personal {
                name: "five".to_string(),
            },
            RuleTarget::Personal {
                name: "six".to_string(),
            },
        ];

        for target in &targets {
            record_recent_rule_target(dir.path(), target);
        }
        record_recent_rule_target(dir.path(), &targets[2]);

        assert_eq!(
            load_recent_rule_targets(dir.path()),
            vec![
                targets[2].clone(),
                targets[5].clone(),
                targets[4].clone(),
                targets[3].clone(),
                targets[1].clone(),
            ]
        );
    }

    #[test]
    fn test_remote_group_failure_backoff_suppresses_immediate_retry() {
        clear_remote_group_failure();
        assert!(!remote_group_failure_backoff_active());

        assert!(record_remote_group_failure());
        assert!(remote_group_failure_backoff_active());
        assert!(!record_remote_group_failure());
        assert!(remote_group_failure_backoff_active());

        clear_remote_group_failure();
        assert!(!remote_group_failure_backoff_active());
        assert!(record_remote_group_failure());
        clear_remote_group_failure();
    }
