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
