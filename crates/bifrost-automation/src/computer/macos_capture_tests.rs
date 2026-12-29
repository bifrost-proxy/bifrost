use super::*;

fn mk_win(id: u64, x: f64, y: f64, width: f64, height: f64) -> WindowSummary {
    WindowSummary {
        id,
        app: "1Password".into(),
        bundle_id: Some("com.1password.1password".into()),
        pid: 1,
        title: "Vault".into(),
        x,
        y,
        width,
        height,
        minimized: None,
        is_private_browser: None,
    }
}

#[test]
fn screenshot_frame_maps_image_to_logical_points() {
    let shot = ScreenshotOutput {
        mime_type: "image/jpeg".into(),
        width: Some(1920),
        height: Some(1080),
        logical_width: Some(960.0),
        logical_height: Some(540.0),
        scale_x: Some(2.0),
        scale_y: Some(2.0),
        origin_x: Some(10.0),
        origin_y: Some(20.0),
        ..Default::default()
    };
    let frame = ScreenshotFrame::from_output(&shot).expect("frame");
    assert_eq!(frame.map_image_point(100.0, 200.0), (60.0, 120.0));
}

#[test]
fn fallback_guard_blocks_split_screen_blocked_windows() {
    let err = ensure_fallback_allowed_with_blocked_windows(None, &[999]).unwrap_err();
    assert!(matches!(err, AutomationError::PolicyDenied(_)));
    assert!(err
        .to_string()
        .contains("sensitive blocked app window is visible on screen"));
    assert!(ensure_fallback_allowed_with_blocked_windows(None, &[]).is_ok());
    assert!(ensure_fallback_allowed_with_blocked_windows(Some(101), &[999]).is_ok());
}

#[test]
fn multi_display_bounds_resolution_handles_negative_secondary_screen() {
    let mk = |id, index, x, y, width, height, is_main| DisplayBounds {
        id,
        index,
        x,
        y,
        width,
        height,
        is_main,
    };
    let d = vec![
        mk(1, 1, 0.0, 0.0, 1512.0, 982.0, true),
        mk(2, 2, -1920.0, -100.0, 1920.0, 1080.0, false),
    ];
    assert_eq!(
        resolve_display_rect(&d, None).unwrap(),
        (0.0, 0.0, 1512.0, 982.0, None)
    );
    assert_eq!(
        resolve_display_rect(&d, Some(2)).unwrap(),
        (-1920.0, -100.0, 1920.0, 1080.0, Some(2))
    );
    assert_eq!(resolve_target_display(&d, None).map(|x| x.id), Some(1));
    assert_eq!(resolve_target_display(&d, Some(2)).map(|x| x.id), Some(2));
    assert!(resolve_target_display(&d, Some(99)).is_none());
    assert!(resolve_target_display(&[], None).is_none());
    assert!(matches!(
        resolve_display_rect(&d, Some(0)),
        Err(AutomationError::InvalidArgument(_))
    ));
    assert!(matches!(
        resolve_display_rect(&d, Some(3)),
        Err(AutomationError::InvalidArgument(_))
    ));
    assert_eq!(
        resolve_display_rect(&[], None).unwrap(),
        (0.0, 0.0, 1.0, 1.0, None)
    );
    assert_eq!(
        union_display_bounds(&d),
        Some((-1920.0, -100.0, 3432.0, 1082.0))
    );
    assert_eq!(
        resolve_display_rect_with_options(&d, None, true).unwrap(),
        (-1920.0, -100.0, 3432.0, 1082.0, None)
    );
    assert_eq!(
        resolve_display_rect_with_options(&d, Some(2), true).unwrap(),
        (-1920.0, -100.0, 1920.0, 1080.0, Some(2))
    );
    assert_eq!(
        resolve_display_rect_with_options(&d[..1], None, true).unwrap(),
        (0.0, 0.0, 1512.0, 982.0, None)
    );
    assert_eq!(union_display_bounds(&[]), None);

    let shot = ScreenshotOutput {
        mime_type: "image/jpeg".into(),
        width: Some(1920),
        height: Some(1080),
        logical_width: Some(1920.0),
        logical_height: Some(1080.0),
        scale_x: Some(1.0),
        scale_y: Some(1.0),
        origin_x: Some(-1920.0),
        origin_y: Some(-100.0),
        display_index: Some(2),
        ..Default::default()
    };
    assert_eq!(
        ScreenshotFrame::from_output(&shot)
            .unwrap()
            .map_image_point(100.0, 200.0),
        (-1820.0, 100.0)
    );
}

#[test]
fn compute_redaction_rects_covers_overlap_retina_negative_origin_and_offscreen() {
    let wins = vec![
        mk_win(1, 10.0, 20.0, 100.0, 50.0),
        mk_win(2, -50.0, -20.0, 150.0, 120.0),
        mk_win(3, 950.0, 750.0, 200.0, 100.0),
        mk_win(4, 1200.0, 0.0, 100.0, 100.0),
        mk_win(5, -300.0, 10.0, 100.0, 100.0),
        mk_win(6, 50.0, 50.0, 0.0, 40.0),
    ];
    assert_eq!(
        compute_redaction_rects(0.0, 0.0, 1.0, 1.0, 1000, 800, &wins),
        vec![
            (10.0, 730.0, 100.0, 50.0),
            (0.0, 700.0, 100.0, 100.0),
            (950.0, 0.0, 50.0, 50.0),
        ]
    );

    let cover = vec![mk_win(7, -100.0, -100.0, 2000.0, 2000.0)];
    assert_eq!(
        compute_redaction_rects(0.0, 0.0, 1.0, 1.0, 1000, 800, &cover),
        vec![(0.0, 0.0, 1000.0, 800.0)]
    );

    assert_eq!(
        compute_redaction_rects(0.0, 0.0, 2.0, 2.0, 2000, 1600, &wins[..1]),
        vec![(20.0, 1460.0, 200.0, 100.0)]
    );

    let neg_win = vec![mk_win(8, -1820.0, 0.0, 300.0, 200.0)];
    assert_eq!(
        compute_redaction_rects(-1920.0, -100.0, 1.0, 1.0, 1920, 1080, &neg_win),
        vec![(100.0, 780.0, 300.0, 200.0)]
    );

    assert!(compute_redaction_rects(0.0, 0.0, 0.0, 1.0, 1000, 800, &wins).is_empty());
    assert!(compute_redaction_rects(0.0, 0.0, 1.0, 1.0, 0, 800, &wins).is_empty());
}

#[cfg(target_os = "macos")]
#[test]
fn main_display_bounds_and_active_displays_return_positive_dimensions() {
    let (_, _, w, h) = main_display_bounds();
    assert!(w > 0.0 && h > 0.0);
    let displays = active_displays();
    assert!(!displays.is_empty());
    assert_eq!(displays[0].index, 1);
    assert!(displays.iter().all(|d| d.width > 0.0 && d.height > 0.0));
    assert!(displays.iter().any(|d| d.is_main));
}

#[test]
fn screenshot_format_parsing_and_app_primary_window_resolution() {
    assert_eq!(
        ScreenshotFormat::parse(None).unwrap(),
        ScreenshotFormat::Jpeg
    );
    assert_eq!(
        ScreenshotFormat::parse(Some("  ")).unwrap(),
        ScreenshotFormat::Jpeg
    );
    assert_eq!(
        ScreenshotFormat::parse(Some("jpg")).unwrap(),
        ScreenshotFormat::Jpeg
    );
    assert_eq!(
        ScreenshotFormat::parse(Some("image/jpeg")).unwrap(),
        ScreenshotFormat::Jpeg
    );
    assert_eq!(
        ScreenshotFormat::parse(Some("PNG")).unwrap(),
        ScreenshotFormat::Png
    );
    assert_eq!(
        ScreenshotFormat::parse(Some("image/png")).unwrap(),
        ScreenshotFormat::Png
    );
    assert!(ScreenshotFormat::parse(Some("webp")).is_err());
    assert_eq!(ScreenshotFormat::Jpeg.mime_type(), "image/jpeg");
    assert_eq!(ScreenshotFormat::Png.mime_type(), "image/png");

    let windows = vec![
        WindowSummary {
            id: 1,
            app: "Microsoft Edge".into(),
            bundle_id: Some("com.microsoft.edgemac".into()),
            pid: 10,
            title: "Helper".into(),
            x: 0.0,
            y: 0.0,
            width: 10.0,
            height: 10.0,
            minimized: None,
            is_private_browser: None,
        },
        WindowSummary {
            id: 2,
            app: "Microsoft Edge Helper".into(),
            bundle_id: Some("com.microsoft.edgemac.helper".into()),
            pid: 11,
            title: "Overlay".into(),
            x: 0.0,
            y: 0.0,
            width: 800.0,
            height: 600.0,
            minimized: None,
            is_private_browser: None,
        },
        WindowSummary {
            id: 3,
            app: "Microsoft Edge".into(),
            bundle_id: Some("com.microsoft.edgemac".into()),
            pid: 10,
            title: "Main Window".into(),
            x: 20.0,
            y: 30.0,
            width: 1200.0,
            height: 900.0,
            minimized: None,
            is_private_browser: None,
        },
    ];

    assert_eq!(
        resolve_app_primary_window(&windows, Some("Microsoft Edge"), None).map(|w| w.id),
        Some(3)
    );
    assert_eq!(
        resolve_app_primary_window(&windows, Some("edge"), None).map(|w| w.id),
        Some(2)
    );
    assert_eq!(
        resolve_app_primary_window(&windows, None, Some("com.microsoft.edgemac")).map(|w| w.id),
        Some(3)
    );
    assert_eq!(
        resolve_app_primary_window(&windows[..1], Some("Microsoft Edge"), None).map(|w| w.id),
        Some(1)
    );
    assert_eq!(
        resolve_app_primary_window(&windows[..1], Some("edge"), None).map(|w| w.id),
        Some(1)
    );
    assert!(resolve_app_primary_window(&windows, Some("NonExistent"), None).is_none());
    assert!(resolve_app_primary_window(&windows, None, None).is_none());
}

#[cfg(target_os = "macos")]
#[test]
fn redact_blocked_windows_image_and_cgimage_redaction_cover_jpeg_png_and_display_fast_path() {
    assert!(
        redact_blocked_windows_image(&[], &[(0.0, 0.0, 4.0, 4.0)], ScreenshotFormat::Jpeg)
            .is_none()
    );
    assert!(redact_blocked_windows_image(
        b"not-an-image",
        &[(0.0, 0.0, 4.0, 4.0)],
        ScreenshotFormat::Jpeg
    )
    .is_none());
    let (sample_jpeg, sample_png) = unsafe {
        let ctx = create_rgba_bitmap_ctx(16, 16).expect("ctx");
        CGContextSetRGBFillColor(ctx, 1.0, 1.0, 1.0, 1.0);
        CGContextFillRect(ctx, CGRect::new(0.0, 0.0, 16.0, 16.0));
        let img = CGBitmapContextCreateImage(ctx);
        CGContextRelease(ctx);
        let jpeg = encode_cgimage(img, 0, ScreenshotFormat::Jpeg).expect("encode jpeg");
        let png = encode_cgimage(img, 0, ScreenshotFormat::Png).expect("encode png");
        let direct_redacted =
            redact_and_encode_cgimage(img, &[(0.0, 0.0, 8.0, 8.0)], 0, ScreenshotFormat::Png)
                .expect("direct cgimage redaction");
        assert!(direct_redacted.starts_with(b"\x89PNG\r\n\x1a\n"));
        assert_ne!(direct_redacted, png);
        let direct_unredacted =
            redact_and_encode_cgimage(img, &[], 0, ScreenshotFormat::Jpeg).expect("unredacted");
        assert_eq!(direct_unredacted, jpeg);
        CGImageRelease(img);
        (jpeg, png)
    };
    assert!(sample_png.starts_with(b"\x89PNG\r\n\x1a\n"));
    assert_eq!(read_image_dimensions(&sample_png), Some((16, 16)));
    assert_eq!(
        redact_blocked_windows_image(&sample_jpeg, &[], ScreenshotFormat::Jpeg).as_deref(),
        Some(sample_jpeg.as_slice())
    );
    let redacted = redact_blocked_windows_image(
        &sample_jpeg,
        &[(0.0, 0.0, 8.0, 8.0)],
        ScreenshotFormat::Jpeg,
    )
    .expect("redacted jpeg");
    assert_eq!(read_image_dimensions(&redacted), Some((16, 16)));
    assert_ne!(redacted, sample_jpeg);

    let redacted_png =
        redact_blocked_windows_image(&sample_png, &[(0.0, 0.0, 8.0, 8.0)], ScreenshotFormat::Png)
            .expect("redacted png");
    assert!(redacted_png.starts_with(b"\x89PNG\r\n\x1a\n"));
    assert_eq!(read_image_dimensions(&redacted_png), Some((16, 16)));
    assert_ne!(redacted_png, sample_png);

    assert_eq!(
        downscale_image_with_sips(sample_jpeg.clone(), 0, ScreenshotFormat::Jpeg),
        sample_jpeg
    );
    assert_eq!(
        downscale_image_with_sips(sample_jpeg.clone(), 32, ScreenshotFormat::Jpeg),
        sample_jpeg
    );
    let resized_jpg = downscale_image_with_sips(sample_jpeg, 8, ScreenshotFormat::Jpeg);
    assert_eq!(read_image_dimensions(&resized_jpg), Some((8, 8)));
    let resized_png = downscale_image_with_sips(sample_png, 8, ScreenshotFormat::Png);
    assert!(resized_png.starts_with(b"\x89PNG\r\n\x1a\n"));
    assert_eq!(read_image_dimensions(&resized_png), Some((8, 8)));

    // Exercise CGDisplayCreateImage fast path cleanly (works with or without Screen Recording TCC).
    let displays = active_displays();
    if let Some(main_d) = displays.first() {
        let _ = try_cgdisplay_capture(main_d, 640, &[], &[], ScreenshotFormat::Jpeg);
        // Incomplete blocked window metadata returns None so caller enforces fail-closed policy.
        assert!(
            try_cgdisplay_capture(main_d, 640, &[999_999], &[], ScreenshotFormat::Jpeg).is_none()
        );
        // Complete blocked window metadata redacts in-memory cleanly!
        let fake_blocked = vec![mk_win(999_999, main_d.x, main_d.y, 100.0, 100.0)];
        let _ = try_cgdisplay_capture(
            main_d,
            640,
            &[999_999],
            &fake_blocked,
            ScreenshotFormat::Jpeg,
        );
        assert!(
            redact_and_encode_cgimage(std::ptr::null_mut(), &[], 0, ScreenshotFormat::Jpeg)
                .is_none()
        );
        let _ = capture_screenshot_with_format(
            None,
            None,
            false,
            ScreenshotFormat::Jpeg,
            640,
            &[],
            &[],
        );
        let _ = capture_screenshot_with_format(
            None,
            Some(main_d.index),
            false,
            ScreenshotFormat::Png,
            640,
            &[999_999],
            &fake_blocked,
        );
        let _ = capture_screenshot_with_format(
            Some(999_999_999),
            None,
            false,
            ScreenshotFormat::Jpeg,
            640,
            &[],
            &[],
        );
    }
}

#[test]
fn sck_pixel_size_scaling_preserves_aspect_ratio_and_handles_edge_cases() {
    // Retina 2x landscape downscaled to max_width=1920.
    assert_eq!(
        compute_sck_target_pixel_size(1512.0, 982.0, 2.0, 2.0, 1920),
        (1920, 1247)
    );
    // Native 1x display already within max_width=1920 stays untouched.
    assert_eq!(
        compute_sck_target_pixel_size(1920.0, 1080.0, 1.0, 1.0, 1920),
        (1920, 1080)
    );
    // max_width=0 preserves full Retina pixels.
    assert_eq!(
        compute_sck_target_pixel_size(1512.0, 982.0, 2.0, 2.0, 0),
        (3024, 1964)
    );
    // Portrait display bounds height to max_width while preserving aspect ratio.
    assert_eq!(
        compute_sck_target_pixel_size(1080.0, 1920.0, 2.0, 2.0, 1920),
        (1080, 1920)
    );
    // Non-finite, zero, and negative inputs clamp safely to >= (1, 1).
    assert_eq!(
        compute_sck_target_pixel_size(0.0, -5.0, f64::NAN, 0.0, 1920),
        (1, 1)
    );
}

#[test]
fn blocked_window_exclusion_verification_merge_and_telemetry_helpers() {
    let excluded: HashSet<u64> = [101, 202].into_iter().collect();
    assert!(find_unexcluded_blocked_window_ids(&[101, 202], &excluded).is_empty());
    assert_eq!(
        find_unexcluded_blocked_window_ids(&[101, 303, 303, 404], &excluded),
        vec![303, 404]
    );
    assert!(find_unexcluded_blocked_window_ids(&[], &excluded).is_empty());

    let defaults = vec![
        "1Password".to_string(),
        "Keychain Access".to_string(),
        "Passwords".to_string(),
    ];
    let extras = vec![
        "  1password ".to_string(),
        "".to_string(),
        "CustomVault".to_string(),
        "customvault".to_string(),
    ];
    assert_eq!(
        merge_blocked_apps(&defaults, &extras),
        vec!["1Password", "Keychain Access", "Passwords", "CustomVault"]
    );

    set_running_in_cua_helper(true);
    assert!(is_running_in_cua_helper());
    set_running_in_cua_helper(false);
    assert!(!is_running_in_cua_helper());

    assert_eq!(format_capture_method("sck", false), "sck");
    assert_eq!(format_capture_method("sck", true), "helper_sck");
    assert_eq!(
        format_capture_method("sck_stream", true),
        "helper_sck_stream"
    );
    assert_eq!(format_capture_method("helper_sck", true), "helper_sck");
    assert_eq!(format_capture_method("cgdisplay", true), "helper_cgdisplay");
    assert_eq!(
        format_capture_method("screencapture_fallback", true),
        "screencapture_fallback"
    );
    assert_eq!(
        format_capture_method("cgwindowlist_fallback", true),
        "cgwindowlist_fallback"
    );

    // Fail-closed security, abort, validation, and not-found errors must NEVER fall back.
    assert!(!is_helper_capture_fallback_allowed(
        &AutomationError::PolicyDenied("blocked".into())
    ));
    assert!(!is_helper_capture_fallback_allowed(
        &AutomationError::Aborted("esc".into())
    ));
    assert!(!is_helper_capture_fallback_allowed(
        &AutomationError::InvalidArgument("bad".into())
    ));
    assert!(!is_helper_capture_fallback_allowed(
        &AutomationError::NotFound("no window".into())
    ));
    // Transient / permission / unsupported errors may gracefully fall back locally.
    assert!(is_helper_capture_fallback_allowed(
        &AutomationError::PermissionDenied("no sr".into())
    ));
    assert!(is_helper_capture_fallback_allowed(
        &AutomationError::Unsupported("old helper".into())
    ));
    assert!(is_helper_capture_fallback_allowed(
        &AutomationError::ComputerUse("disconnect".into())
    ));
    assert!(is_helper_capture_fallback_allowed(&AutomationError::Io(
        std::io::Error::other("eof")
    )));
}

#[cfg(target_os = "macos")]
#[test]
fn sck_capabilities_and_fail_closed_capture_invariants_hold() {
    let caps = crate::computer::macos_sck::probe_sck_capabilities();
    // On macOS 12.3+ runners ScreenCaptureKit loads dynamically without crashing.
    assert_eq!(
        caps.available,
        caps.screenshot_manager_available || caps.stream_available
    );
    // Invalidate warm stream is always safe even when no stream is active.
    crate::computer::macos_sck::invalidate_warm_stream();

    let displays = active_displays();
    if let Some(main_d) = displays.first() {
        // Direct capture_screenshot_with_context must reject a blocked target window fail-closed.
        let blocked_err = capture_screenshot_with_context(
            Some(999_999),
            None,
            false,
            ScreenshotFormat::Jpeg,
            640,
            &[999_999],
            &[],
            &[],
            false,
        )
        .unwrap_err();
        assert!(matches!(blocked_err, AutomationError::PolicyDenied(_)));

        // Blocked target window must be rejected immediately by SCK window capture.
        assert!(crate::computer::macos_sck::try_sck_window_capture(
            999_999,
            &displays,
            &[],
            640,
            &[999_999],
            ScreenshotFormat::Jpeg,
        )
        .is_none());

        // Missing blocked-window bounds must fail closed in SCK display capture.
        assert!(crate::computer::macos_sck::try_sck_display_capture(
            main_d,
            640,
            &[999_999],
            &[],
            &[],
            ScreenshotFormat::Jpeg,
        )
        .is_none());

        // When Screen Recording permission is granted, live capture returns valid metadata and telemetry.
        if macos_has_screen_recording_permission() {
            if let Ok(shot) = capture_screenshot_with_context(
                None,
                None,
                false,
                ScreenshotFormat::Jpeg,
                640,
                &[],
                &[],
                &[],
                true,
            ) {
                assert_eq!(shot.mime_type, "image/jpeg");
                assert_eq!(shot.coordinate_space.as_deref(), Some("image"));
                assert!(shot.width.unwrap_or(0) > 0);
                assert!(shot.height.unwrap_or(0) > 0);
                assert!(shot
                    .capture_method
                    .as_deref()
                    .is_some_and(|m| !m.is_empty()));
                let frame = ScreenshotFrame::from_output(&shot).expect("valid frame");
                let (lx, ly) = frame.map_image_point(0.0, 0.0);
                assert_eq!((lx, ly), (main_d.x, main_d.y));
            }
        }
    }
}

#[cfg(target_os = "macos")]
#[test]
fn native_crop_before_scaling_uses_encoded_dimensions() {
    let png = unsafe {
        let ctx = create_rgba_bitmap_ctx(3840, 600).unwrap();
        let img = CGBitmapContextCreateImage(ctx);
        CGContextRelease(ctx);
        let bytes = encode_cgimage(img, 0, ScreenshotFormat::Png).unwrap();
        CGImageRelease(img);
        bytes
    };
    let input = ScreenshotOutput {
        data_base64: base64::engine::general_purpose::STANDARD.encode(png),
        width: Some(3840),
        height: Some(600),
        logical_width: Some(1920.0),
        logical_height: Some(300.0),
        origin_x: Some(-1920.0),
        origin_y: Some(0.0),
        ..Default::default()
    };
    let region = CaptureRegion {
        x: -1800.0,
        y: 20.0,
        width: 320.0,
        height: 200.0,
    };
    for (limit, w, h) in [(1920, 640, 400), (320, 320, 200)] {
        let cropped =
            crop_screenshot_output(input.clone(), region, ScreenshotFormat::Png, limit).unwrap();
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(&cropped.data_base64)
            .unwrap();
        assert_eq!(read_image_dimensions(&bytes), Some((w, h)));
        assert_eq!(
            (cropped.image_width, cropped.image_height),
            (Some(w), Some(h))
        );
        let frame = ScreenshotFrame::from_output(&cropped).unwrap();
        assert_eq!(
            frame.map_image_point(w as f64 / 2., h as f64 / 2.),
            (-1640., 120.)
        );
    }
}
