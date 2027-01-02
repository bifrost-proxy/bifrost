use super::*;
use http_body_util::BodyExt;
use std::collections::HashMap;

struct FixedRules(ResolvedRules);

impl RulesResolver for FixedRules {
    fn resolve_with_context(
        &self,
        _url: &str,
        _method: &str,
        _req_headers: &HashMap<String, String>,
        _req_cookies: &HashMap<String, String>,
    ) -> ResolvedRules {
        self.0.clone()
    }
}

async fn call_decoded(
    rules: ResolvedRules,
    admin_state: Option<Arc<AdminState>>,
    path: &str,
) -> Response<BoxBody> {
    let request = Request::builder()
        .method(hyper::Method::GET)
        .uri(path)
        .header(hyper::header::HOST, "parity.test")
        .header(hyper::header::ORIGIN, "https://origin.test")
        .body(empty_body())
        .unwrap();
    handle_decoded_request(
        request,
        "parity.test",
        443,
        "REQ-parity-test",
        admin_state,
        Arc::new(FixedRules(rules)),
        true,
        64 * 1024,
        16 * 1024,
        true,
        "127.0.0.1".to_string(),
        None,
        None,
        None,
        None,
        19500,
        None,
        false,
    )
    .await
    .unwrap()
}

async fn collect_body(response: Response<BoxBody>) -> String {
    let collected = response.into_body().collect().await.unwrap().to_bytes();
    String::from_utf8_lossy(&collected).into_owned()
}

#[tokio::test]
async fn decoded_redirect_and_location_href_apply_res_headers_and_record_traffic() {
    let harness = crate::runtime::test_support::TestProxyRuntime::builder()
        .port(19501)
        .build();
    let state = harness.state();

    let redirect_resp = call_decoded(
        ResolvedRules {
            redirect: Some("https://parity.test/target".to_string()),
            redirect_status: Some(301),
            res_headers: vec![("X-Mock-Redirect".to_string(), "yes".to_string())],
            ..Default::default()
        },
        Some(Arc::clone(&state)),
        "/old",
    )
    .await;
    assert_eq!(redirect_resp.status(), hyper::StatusCode::MOVED_PERMANENTLY);
    assert_eq!(
        redirect_resp.headers()[hyper::header::LOCATION],
        "https://parity.test/target"
    );
    assert_eq!(redirect_resp.headers()["x-mock-redirect"], "yes");

    let location_resp = call_decoded(
        ResolvedRules {
            location_href: Some("https://parity.test/landing".to_string()),
            res_headers: vec![("X-Mock-Loc".to_string(), "ok".to_string())],
            ..Default::default()
        },
        Some(state),
        "/jump",
    )
    .await;
    assert_eq!(location_resp.status(), hyper::StatusCode::OK);
    assert_eq!(location_resp.headers()["x-mock-loc"], "ok");
    let location_body = collect_body(location_resp).await;
    assert!(location_body.contains("location.href = \"https://parity.test/landing\""));
}

#[tokio::test]
async fn decoded_inline_file_template_rawfile_and_remote_file_cover_all_branches() {
    let harness = crate::runtime::test_support::TestProxyRuntime::builder()
        .port(19502)
        .build();
    let state = harness.state();

    let inline_file_resp = call_decoded(
        ResolvedRules {
            mock_file: Some("(inline-file-body)".to_string()),
            status_code: Some(201),
            res_headers: vec![("X-Inline-File".to_string(), "1".to_string())],
            ..Default::default()
        },
        Some(Arc::clone(&state)),
        "/inline-file",
    )
    .await;
    assert_eq!(inline_file_resp.status(), hyper::StatusCode::CREATED);
    assert_eq!(inline_file_resp.headers()["x-inline-file"], "1");
    assert_eq!(collect_body(inline_file_resp).await, "inline-file-body");

    let inline_tpl_resp = call_decoded(
        ResolvedRules {
            mock_template: Some(r#"({"host":"${host}","path":"${pathname}"})"#.to_string()),
            res_headers: vec![("X-Inline-Tpl".to_string(), "2".to_string())],
            ..Default::default()
        },
        Some(Arc::clone(&state)),
        "/tpl-check?a=1",
    )
    .await;
    assert_eq!(inline_tpl_resp.status(), hyper::StatusCode::OK);
    assert_eq!(inline_tpl_resp.headers()["x-inline-tpl"], "2");
    let tpl_body = collect_body(inline_tpl_resp).await;
    assert!(tpl_body.contains("\"host\":\"parity.test\""));
    assert!(tpl_body.contains("\"path\":\"/tpl-check?a=1\""));

    let inline_raw_resp = call_decoded(
        ResolvedRules {
            mock_rawfile: Some(
                "(HTTP/1.1 202 Accepted\\r\\nX-Raw-Line: ok\\r\\n\\r\\nraw-inline-body)"
                    .to_string(),
            ),
            res_headers: vec![("X-Inline-Raw".to_string(), "3".to_string())],
            ..Default::default()
        },
        Some(Arc::clone(&state)),
        "/raw-inline",
    )
    .await;
    assert_eq!(inline_raw_resp.status(), hyper::StatusCode::ACCEPTED);
    assert_eq!(inline_raw_resp.headers()["x-raw-line"], "ok");
    assert_eq!(inline_raw_resp.headers()["x-inline-raw"], "3");
    assert_eq!(collect_body(inline_raw_resp).await, "raw-inline-body");

    let remote_server = wiremock::MockServer::start().await;
    wiremock::Mock::given(wiremock::matchers::method("GET"))
        .and(wiremock::matchers::path("/remote.txt"))
        .respond_with(
            wiremock::ResponseTemplate::new(200)
                .insert_header("Content-Type", "text/plain")
                .set_body_string("remote-mock-payload"),
        )
        .mount(&remote_server)
        .await;

    let remote_ok_resp = call_decoded(
        ResolvedRules {
            mock_file: Some(format!("{}/remote.txt", remote_server.uri())),
            res_headers: vec![("X-Remote-Header".to_string(), "remote".to_string())],
            ..Default::default()
        },
        Some(Arc::clone(&state)),
        "/remote-ok",
    )
    .await;
    assert_eq!(remote_ok_resp.status(), hyper::StatusCode::OK);
    assert_eq!(remote_ok_resp.headers()["x-remote-header"], "remote");
    assert_eq!(collect_body(remote_ok_resp).await, "remote-mock-payload");

    let closed_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let closed_addr = closed_listener.local_addr().unwrap();
    drop(closed_listener);
    let remote_fail_resp = call_decoded(
        ResolvedRules {
            mock_file: Some(format!("http://{}/unreachable", closed_addr)),
            ..Default::default()
        },
        Some(state),
        "/remote-fail",
    )
    .await;
    assert_eq!(remote_fail_resp.status(), hyper::StatusCode::BAD_GATEWAY);
}
