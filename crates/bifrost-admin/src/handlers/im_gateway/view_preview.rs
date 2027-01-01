use super::*;
use crate::im_gateway::view_preview::{preview_batch, ViewSpec, MAX_TREE_PAGES};
use tokio::sync::Semaphore;

pub(super) static RENDERS: Semaphore = Semaphore::const_new(2);

fn window(query: Option<&str>) -> Option<(usize, usize)> {
    let mut pages = None;
    let mut first = None;
    if let Some(raw) = query {
        for p in raw.split('&') {
            let (key, val) = p.split_once('=')?;
            let n = val.parse::<usize>().ok()?;
            if val != n.to_string() {
                return None;
            }
            match key {
                "pages" if n <= 3 && pages.is_none() => pages = Some(n),
                "from_page" if (1..=MAX_TREE_PAGES).contains(&n) && first.is_none() => {
                    first = Some(n)
                }
                _ => return None,
            }
        }
    }
    Some((first.unwrap_or(1), pages.unwrap_or(3)))
}

pub(super) async fn handle(
    req: Request<Incoming>,
    service: &ImGatewayService,
) -> Response<BoxBody> {
    if req.method() != Method::POST {
        return method_not_allowed();
    }
    let Some((first, pages)) = window(req.uri().query()) else {
        return error_response(
            StatusCode::BAD_REQUEST,
            "Expected pages=0..3 and optional from_page=1..128",
        );
    };
    let Ok(body) = http_body_util::Limited::new(req.into_body(), 64 * 1024)
        .collect()
        .await
    else {
        return error_response(StatusCode::PAYLOAD_TOO_LARGE, "ViewSpec exceeds 64 KiB");
    };
    let spec = match serde_json::from_slice::<ViewSpec>(&body.to_bytes()) {
        Ok(spec) => spec,
        Err(e) => {
            return error_response(
                StatusCode::BAD_REQUEST,
                &format!(
                    "Invalid ViewSpec at line {}, column {}",
                    e.line(),
                    e.column()
                ),
            )
        }
    };
    // Only query provider capabilities. No configured account, target, or send path.
    let caps = |provider_type: ImProviderType| {
        let config: ImProviderConfig = serde_json::from_value(serde_json::json!({
            "id":"preview","display_name":"preview","provider_type":provider_type
        }))
        .expect("valid anonymous preview config");
        service
            .provider_client(&config)
            .channel_capabilities(&config)
    };
    let feishu = caps(ImProviderType::Feishu);
    let weixin = caps(ImProviderType::Weixin);
    let permit = RENDERS.try_acquire().ok();
    let rendered = tokio::task::spawn_blocking(move || {
        let busy = pages > 0 && permit.is_none();
        let _guard = permit;
        let mut output =
            preview_batch(spec, &feishu, &weixin, first, if busy { 0 } else { pages })?;
        if busy && output["image_status"] == "disabled" {
            output["image_status"] = "busy".into();
        }
        Ok::<_, &'static str>(output)
    })
    .await;
    match rendered {
        Ok(Ok(output)) => json_response(&output),
        Ok(Err(error)) => error_response(StatusCode::BAD_REQUEST, error),
        Err(_) => error_response(StatusCode::INTERNAL_SERVER_ERROR, "View rendering failed"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::handlers::im_gateway::owner_approval_tests::start_im_gateway_test_server;
    use serde_json::Value;

    #[test]
    fn view_preview_window_is_strict() {
        assert_eq!(window(None), Some((1, 3)));
        assert_eq!(window(Some("from_page=4&pages=2")), Some((4, 2)));
        assert_eq!(window(Some("pages=1&from_page=128")), Some((128, 1)));
        for bad in [
            "",
            "pages=1&pages=2",
            "from_page=0",
            "from_page=129",
            "pages=+1",
            "pages=01",
            "cursor=1",
            "from_page=2&from_page=2",
        ] {
            assert_eq!(window(Some(bad)), None);
        }
    }
    #[tokio::test]
    async fn view_preview_offline_http_negotiation_and_input_limits() {
        let temp = tempfile::tempdir().unwrap();
        let service = Arc::new(ImGatewayService::new(temp.path()));
        let base = start_im_gateway_test_server(service).await;
        let url = format!("{base}/_bifrost/api/im-gateway/view-preview");
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        assert_eq!(
            client.get(&url).send().await.unwrap().status(),
            StatusCode::METHOD_NOT_ALLOWED
        );
        for (query, body, status) in [
            ("?pages=4", "{}", 400),
            ("", "{", 400),
            ("", &"x".repeat(65537), 413),
            (
                "",
                r#"{"version":1,"view":{"type":"Review","ref":"X"}}"#,
                400,
            ),
        ] {
            assert_eq!(
                client
                    .post(format!("{url}{query}"))
                    .body(body.to_owned())
                    .send()
                    .await
                    .unwrap()
                    .status()
                    .as_u16(),
                status
            );
        }
        let month = include_str!("../../../../../web/src/pages/ViewPreview/fixtures/month.json");
        let review = include_str!("../../../../../web/src/pages/ViewPreview/fixtures/review.json");
        let energy = include_str!("../../../../../web/src/pages/ViewPreview/fixtures/energy.json");
        for (body, query) in [
            (month, "?pages=0"),
            (review, "?pages=1"),
            (energy, "?pages=2"),
            (month, ""),
        ] {
            let result = client
                .post(format!("{url}{query}"))
                .body(body)
                .send()
                .await
                .unwrap()
                .error_for_status()
                .unwrap()
                .json::<Value>()
                .await
                .unwrap();
            assert_eq!(result["feishu"]["schema"], "2.0");
            assert!(result["text"]
                .as_str()
                .unwrap()
                .contains(result["web"]["summary"]["title"].as_str().unwrap()));
            if query == "?pages=0" {
                assert_eq!(result["images"], serde_json::json!([]));
            }
            if body == review {
                assert_eq!(result["web"]["choices"][0]["action"], "A12.approve");
                let body = &result["feishu"]["body"]["elements"];
                assert_eq!(body[2]["tag"], "markdown");
                for i in [0, 1] {
                    let button = &body[3]["columns"][i]["elements"][0];
                    assert_eq!(button["disabled"], true);
                    assert_eq!(
                        button["behaviors"][0]["value"],
                        serde_json::json!({"preview_only":true})
                    );
                }
                assert!(result["text"].as_str().unwrap().contains("拒绝 A12"));
            } else {
                assert_eq!(
                    result["web"]["components"],
                    serde_json::from_str::<Value>(body).unwrap()["view"]["components"]
                );
            }
            if body == energy {
                assert_eq!(result["ticks"][0], "早晨通勤\n充电时段");
                let text = result["text"].as_str().unwrap();
                assert!(text.find("主要用电设备").unwrap() < text.find("早晨通勤").unwrap());
            }
        }
    }
}
