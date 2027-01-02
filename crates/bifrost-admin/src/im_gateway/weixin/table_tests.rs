use super::*;
use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use hyper::{body::Incoming, server::conn::http1, service::service_fn, Request, Response};
use hyper_util::rt::TokioIo;
use serde_json::{json, Value};

const WIDE: &str = "Desk | Mon | Tue | Wed | Thu | Fri\n--- | ---: | ---: | ---: | ---: | ---:\nNorth | 10 | 22 | 11 | 40 | 30";
const MENU: &str =
    "星期 | 午餐 | 晚餐\n:--- | :---: | ---:\n周一 | **米饭** | 汤\\|面\n周二 | | 水果";
const REPORT: &str = "| 门店 | 营业额（元） | 订单量 | 环比 | 当日推荐 | 备货建议 |\n|:---|---:|---:|---:|:---:|:---|\n| **西湖店** | 12,680 | 386 | +8.6% | 桂花藕粉 | 午间客流稳定，提前备好当季桂花和莲藕。 |\n| 武林店 | 9,520 | 287 | +3.2% | 龙井虾仁 | 鲜虾分批处理，晚市按需补货。 |\n| 滨江店 | 15,430 | 421 | +12.5% | 片儿川 | 工作日外卖订单集中，增加面条和雪菜备货。 |\n| 运河店 | 8,760 | 251 | -1.8% | 葱包桧 | 保持常规库存。 |";
const LUNCH: &str = "| 午餐示例 | 菜品 | 数量 | 单价 | 小计 | 点餐备注 |\n|:---|:---|---:|---:|---:|:---|\n| 招牌 | 片皮鸭 | 1 | 138 | 138 | 片皮配薄饼 |\n| 海鲜 | 黄花鱼 | 1 | 98 | 98 | 先确认按份还是按重量计价 |\n| 热菜 | 黑豆腐 | 1 | 48 | 48 | 少油 |\n| 蔬菜 | 时蔬 | 1 | 38 | 38 | 清炒 |\n| 主食 | 米饭茶位 | 5 | 8.2 | 41 | 按人数 |\n| 合计 | | | | 363 | 约363元 |";

#[derive(Default)]
pub(crate) struct Capture {
    pub(crate) messages: Vec<Value>,
    uploads: usize,
    ciphertext: Vec<Vec<u8>>,
}

pub(crate) async fn table_mock(
    mode: &'static str,
) -> (ImProviderConfig, Arc<parking_lot::Mutex<Capture>>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut cfg = test_provider();
    let url = format!("http://{}", listener.local_addr().unwrap());
    cfg.base_url = Some(url.clone());
    let capture = Arc::new(parking_lot::Mutex::new(Capture::default()));
    let records = capture.clone();
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let records = records.clone();
            let url = url.clone();
            tokio::spawn(async move {
                let handler = service_fn(move |req: Request<Incoming>| {
                    let records = records.clone();
                    let url = url.clone();
                    async move {
                        let path = req.uri().path().to_owned();
                        let bytes = req.into_body().collect().await.unwrap().to_bytes();
                        let mut capture = records.lock();
                        let mut response = Response::builder();
                        let data = match path.as_str() {
                            "/ilink/bot/getuploadurl" => {
                                capture.uploads += 1;
                                if mode == "upload" {
                                    json!({"ret":1})
                                } else {
                                    json!({"ret":0,"upload_param":"local","upload_full_url":format!("{url}/cdn")})
                                }
                            }
                            "/cdn" => {
                                capture.ciphertext.push(bytes.to_vec());
                                response = response.header("x-encrypted-param", "local");
                                json!({})
                            }
                            "/ilink/bot/sendmessage" => {
                                let body: Value = serde_json::from_slice(&bytes).unwrap();
                                let image = body["msg"]["item_list"][0]["type"] == 2;
                                capture.messages.push(body["msg"].clone());
                                match mode {
                                    "oversize" if capture.messages.len() == 1 => {
                                        json!({"ret":40003,"errmsg":"message too long"})
                                    }
                                    "oversize_page"
                                        if capture.uploads == 2 && capture.messages.len() <= 4 =>
                                    {
                                        json!({"ret":40003,"errmsg":"message too long"})
                                    }
                                    "second" if image && capture.uploads == 2 => {
                                        json!({"ret":429,"errmsg":"rate limited"})
                                    }
                                    "reject_second" if image && capture.uploads == 2 => {
                                        json!({"ret":1,"errmsg":"unsupported"})
                                    }
                                    "reject" if image => json!({"ret":1,"errmsg":"unsupported"}),
                                    "unknown" if image => {
                                        response = response.status(502);
                                        json!({})
                                    }
                                    "limit" if image => json!({"ret":429,"errmsg":"rate limited"}),
                                    _ => {
                                        json!({"ret":0,"message_id":format!("receipt-{}",capture.messages.len())})
                                    }
                                }
                            }
                            _ => panic!("unexpected endpoint {path}"),
                        };
                        Ok::<_, hyper::Error>(
                            response
                                .body(Full::new(Bytes::from(data.to_string())))
                                .unwrap(),
                        )
                    }
                });
                let _ = http1::Builder::new()
                    .serve_connection(TokioIo::new(stream), handler)
                    .await;
            });
        }
    });
    (cfg, capture)
}

pub(crate) fn ready(temp: &tempfile::TempDir, cfg: &ImProviderConfig) -> WeixinProvider {
    let wx = WeixinProvider::new_with_data_dir(temp.path());
    wx.store_context_for_test(cfg, &test_target().receive_id, "table-context")
        .unwrap();
    wx
}

pub(crate) fn kinds(c: &Capture) -> Vec<u64> {
    c.messages
        .iter()
        .map(|m| m["item_list"][0]["type"].as_u64().unwrap())
        .collect()
}

#[tokio::test]
async fn weixin_table_mixed_native_and_png_retries_are_idempotent() {
    let temp = tempfile::tempdir().unwrap();
    let (cfg, capture) = table_mock("ok").await;
    let wx = ready(&temp, &cfg);
    let target = test_target();
    let text = format!("今日安排\n{MENU}\n统计\n{WIDE}\n完毕");
    for _ in 0..2 {
        let receipt = wx
            .text_intent(&cfg, &target, &text, Some("mixed"), Intent::Scheduled)
            .await
            .unwrap();
        assert_eq!(receipt.message_id.as_deref(), Some("receipt-1"));
    }
    let c = capture.lock();
    assert_eq!(kinds(&c), [1, 2, 1]);
    assert_eq!(c.uploads, 1);
    assert_eq!(
        c.messages[0]["item_list"][0]["text_item"]["text"],
        format!("今日安排\n\n{MENU}\n\n统计")
    );
    assert_eq!(c.messages[2]["item_list"][0]["text_item"]["text"], "完毕");
    let key = c.messages[1]["item_list"][0]["image_item"]["aeskey"]
        .as_str()
        .unwrap();
    let png = WeixinProvider::decrypt_aes_128_ecb(&c.ciphertext[0], key, "table").unwrap();
    assert!(image::load_from_memory(&png).unwrap().width() > 500);
}

#[tokio::test]
async fn weixin_table_chinese_png_or_missing_font_fallback() {
    let temp = tempfile::tempdir().unwrap();
    let (cfg, capture) = table_mock("ok").await;
    let wx = ready(&temp, &cfg);
    wx.send_text(&cfg, &test_target(), LUNCH).await.unwrap();
    let c = capture.lock();
    let sample = std::env::var_os("BIFROST_TEST_TABLE_SAMPLE");
    if kinds(&c) == [1] && sample.is_none() {
        assert_eq!(c.messages[0]["item_list"][0]["text_item"]["text"], LUNCH);
        return;
    }
    assert_eq!(kinds(&c), [2]);
    let key = c.messages[0]["item_list"][0]["image_item"]["aeskey"]
        .as_str()
        .unwrap();
    let png = WeixinProvider::decrypt_aes_128_ecb(&c.ciphertext[0], key, "table").unwrap();
    let decoded = image::load_from_memory(&png).unwrap();
    assert_eq!(decoded.width(), 26 * 28 * 3);
    assert_eq!(decoded.height(), (7 * 54 + 38) * 3);
    if let Some(path) = sample {
        std::fs::write(path, png).unwrap();
    }
}

#[tokio::test]
async fn weixin_table_fallback_never_repeats_confirmed_parts() {
    for mode in ["upload", "reject", "limit", "budget"] {
        let temp = tempfile::tempdir().unwrap();
        let (cfg, capture) = table_mock(mode).await;
        let wx = ready(&temp, &cfg);
        let target = test_target();
        let msg = format!("Before\n{WIDE}\nAfter");
        if mode == "budget" {
            wx.window(&cfg, &target.receive_id, true, |window| {
                let policy = WeixinProvider::budget();
                window.used = policy.limit - policy.final_reserve - 1;
                Ok(())
            })
            .unwrap();
        }
        let result = wx
            .text_intent(&cfg, &target, &msg, Some("fallback"), Intent::Scheduled)
            .await;
        if mode == "limit" {
            assert!(matches!(
                result,
                Err(bifrost_core::BifrostError::DeliveryDeferred(_))
            ));
            assert_eq!(kinds(&capture.lock()), [1, 2]);
            let restarted = WeixinProvider::new_with_data_dir(temp.path());
            let mut inbound = json!({
                "message_type": 1, "message_id": "new-window",
                "from_user_id": target.receive_id, "context_token":"next","text":"continue"
            });
            restarted.accept_inbound(&cfg, &mut inbound).await.unwrap();
        } else {
            result.unwrap();
        }
        let c = capture.lock();
        if mode == "budget" {
            assert_eq!(c.uploads, 0);
            assert_eq!(kinds(&c), [1]);
            assert_eq!(
                c.messages[0]["item_list"][0]["text_item"]["text"],
                format!("Before\n\n{WIDE}\n\nAfter")
            );
        } else {
            assert_eq!(c.uploads, 1);
            let texts: Vec<_> = c
                .messages
                .iter()
                .filter_map(|m| m["item_list"][0]["text_item"]["text"].as_str())
                .collect();
            assert_eq!(texts, ["Before", WIDE, "After"]);
        }
    }
}

#[tokio::test]
async fn weixin_table_oversized_prefix_retries_without_losing_the_image_or_suffix() {
    let temp = tempfile::tempdir().unwrap();
    let (cfg, capture) = table_mock("oversize").await;
    let wx = ready(&temp, &cfg);
    let prefix = "x".repeat(1200);
    let body = format!("{prefix}\n{WIDE}\nAfter");
    wx.text_intent(&cfg, &test_target(), &body, Some("long"), Intent::Scheduled)
        .await
        .unwrap();
    let c = capture.lock();
    assert_eq!(kinds(&c), [1, 1, 1, 2, 1]);
    let restored: String = c.messages[1..3]
        .iter()
        .map(|msg| {
            msg["item_list"][0]["text_item"]["text"]
                .as_str()
                .unwrap()
                .split_once("\n\n")
                .unwrap()
                .1
        })
        .collect();
    assert_eq!(restored, prefix);
    assert_eq!(c.messages[4]["item_list"][0]["text_item"]["text"], "After");
    assert_eq!(c.uploads, 1);
}

#[tokio::test]
async fn weixin_table_long_cells_multiple_tables_and_resource_fallback() {
    let long = "| **Region** | Details |\n|:---:|---|\n| West | A long description requiring automatic wrapping at the cell boundary. |\n| East | Use A\\|B |";
    let code = format!("```md\n{WIDE}\n```");
    let mixed = format!("{long}\n{code}\n{WIDE}");
    let (body, spans) = WeixinProvider::render_with_tables(&mixed);
    let plan = table::Plan::prepare("many", &body, spans, 6).await;
    assert_eq!(plan.images.len(), 2);
    assert_eq!(plan.parts.len(), 3);
    assert_eq!(plan.parts[1].1, code.replace('\n', "\n\n"));
    assert_eq!(plan.parts[0].1, long);
    let (body, spans) = WeixinProvider::render_with_tables(REPORT);
    let report = table::Plan::prepare("report", &body, spans, 6).await;
    if std::env::var_os("BIFROST_TEST_TABLE_SAMPLE").is_some() || !report.images.is_empty() {
        assert_eq!(report.parts[0].1, REPORT);
        assert_eq!(report.images.len(), 1);
    }
    let large = "x".repeat(12000);
    for text in [
        format!("{WIDE}\n1|2|3|4|5|6|7"),
        format!("{WIDE}\n1|2|3|4|5|{}", "x".repeat(1024 * 1024)),
        format!(
            "{}\n{}\n{}",
            "x|".repeat(500),
            "-|".repeat(500),
            "x|y\n".repeat(500)
        ),
        format!("{WIDE}\n1|2|3|4|5|{large}"),
        format!("{WIDE}\n1|2|3|4|5|\u{10ffff}"),
        format!("{WIDE}\n\n").repeat(4),
        format!("{WIDE}\n\n").repeat(500),
    ] {
        let (body, spans) = WeixinProvider::render_with_tables(&text);
        assert!(table::Plan::prepare("fallback", &body, spans, 6)
            .await
            .images
            .is_empty());
    }
}

#[tokio::test]
async fn weixin_table_column_groups_only_replay_unconfirmed_cells() {
    let columns = (1..=11).map(|n| format!("Col{n:02}")).collect::<Vec<_>>();
    let values = (1..=11).map(|n| format!("**v{n:02}**")).collect::<Vec<_>>();
    let text = format!(
        "Before\nKey|{}\n---|{}\nK\\|1|{}\nAfter",
        columns.join("|"),
        "---|".repeat(11),
        values.join("|")
    );
    let (rendered, spans) = WeixinProvider::render_with_tables(&text);
    let plan = table::Plan::prepare("wide", &rendered, spans, 6).await;
    assert_eq!(plan.images.len(), 2);
    let first = &plan.parts[1].1;
    let second = &plan.parts[2].1;
    for part in [first, second] {
        assert!(part.starts_with("|Key|"));
        assert!(part.contains("\n|K\\|1|"));
    }
    for (header, value) in columns.iter().zip(&values) {
        assert_ne!(first.contains(value), second.contains(value));
        assert_eq!(first.contains(header), first.contains(value));
        assert_eq!(second.contains(header), second.contains(value));
    }
    for mode in ["second", "reject_second", "oversize_page", "budget"] {
        let temp = tempfile::tempdir().unwrap();
        let (cfg, capture) = table_mock(mode).await;
        let wx = ready(&temp, &cfg);
        let target = test_target();
        if mode == "budget" {
            wx.window(&cfg, &target.receive_id, true, |window| {
                window.used = 1;
                Ok(())
            })
            .unwrap();
        }
        let result = wx
            .text_intent(&cfg, &target, &text, Some("wide"), Intent::Proactive)
            .await;
        if matches!(mode, "second" | "oversize_page") {
            assert!(matches!(
                result,
                Err(bifrost_core::BifrostError::DeliveryDeferred(_))
            ));
            let expected = if mode == "second" {
                vec![1, 2, 2]
            } else {
                vec![1, 2, 2, 1]
            };
            assert_eq!(kinds(&capture.lock()), expected);
            let mut inbound = json!({"message_type":1, "message_id":"next", "from_user_id":target.receive_id,
                "context_token":"next","text":"resume"});
            WeixinProvider::new_with_data_dir(temp.path())
                .accept_inbound(&cfg, &mut inbound)
                .await
                .unwrap();
        } else {
            result.unwrap();
        }
        wx.text_intent(&cfg, &target, &text, Some("wide"), Intent::Proactive)
            .await
            .unwrap();
        let c = capture.lock();
        if mode == "budget" {
            assert_eq!(kinds(&c), [1]);
            assert_eq!(c.messages[0]["item_list"][0]["text_item"]["text"], rendered);
            assert_eq!(c.uploads, 0);
            continue;
        }
        if mode == "oversize_page" {
            assert_eq!(kinds(&c), [1, 2, 2, 1, 1, 1]);
            assert_eq!(c.messages[3]["client_id"], c.messages[4]["client_id"]);
            assert_eq!(c.messages[4]["item_list"][0]["text_item"]["text"], *second);
            assert_eq!(c.messages[5]["item_list"][0]["text_item"]["text"], "After");
            continue;
        }
        assert_eq!(kinds(&c), [1, 2, 2, 1, 1]);
        assert_eq!(c.messages[3]["item_list"][0]["text_item"]["text"], *second);
        assert_eq!(c.messages[4]["item_list"][0]["text_item"]["text"], "After");
        assert_eq!(
            c.messages[2]["client_id"] == c.messages[3]["client_id"],
            mode == "second"
        );
        for (i, ciphertext) in c.ciphertext.iter().enumerate() {
            let msg = &c.messages[i + 1];
            let key = msg["item_list"][0]["image_item"]["aeskey"]
                .as_str()
                .unwrap();
            let png = WeixinProvider::decrypt_aes_128_ecb(ciphertext, key, "page").unwrap();
            assert_eq!(
                png.as_slice(),
                plan.images[msg["client_id"].as_str().unwrap()]
            );
            assert!(png.len() <= MAX_OUTBOUND_IMAGE_BYTES);
        }
    }
}

pub(crate) fn last_reply_only(wx: &WeixinProvider, config: &ImProviderConfig) {
    wx.window(config, &test_target().receive_id, true, |s| {
        s.used = WeixinProvider::budget().limit - 1;
        Ok(())
    })
    .unwrap();
}

// Start at the delivery boundary so runners without CJK fonts still exercise
// the real upload, rejection, final reserve and receipt paths.
#[tokio::test]
async fn plugin_reply_transport_retries_only_explicit_image_rejections() {
    let mut png = std::io::Cursor::new(Vec::new());
    image::RgbImage::new(4, 4)
        .write_to(&mut png, image::ImageFormat::Png)
        .unwrap();
    let png = png.into_inner();
    for mode in [
        "ok", "reject", "oversize", "limit", "unknown", "budget", "upload",
    ] {
        let temp = tempfile::tempdir().unwrap();
        let (cfg, capture) = table_mock(mode).await;
        let wx = ready(&temp, &cfg);
        if mode == "budget" {
            last_reply_only(&wx, &cfg);
        }
        let target = test_target();
        let (kind, result) = wx
            .send_plugin_view(&cfg, &target, "report", "Balance 14", Some(png.clone()))
            .await;
        let c = capture.lock();
        if matches!(mode, "limit" | "unknown") {
            assert_eq!(kind, "image");
            assert!(result.is_err());
            assert_eq!(kinds(&c), [2]);
            continue;
        }
        let receipt = result.unwrap();
        let retry = matches!(mode, "reject" | "oversize");
        assert_eq!(
            receipt.message_id.as_deref(),
            Some(if retry { "receipt-2" } else { "receipt-1" })
        );
        if mode == "ok" {
            assert_eq!(kind, "image");
            assert_eq!(kinds(&c), [2]);
            assert_eq!(decode_view(&c), png);
        } else {
            assert_eq!(kind, "text");
            assert_eq!(kinds(&c), if retry { vec![2, 1] } else { vec![1] });
            assert_eq!(c.uploads, usize::from(mode != "budget"));
            let last = c.messages.last().unwrap();
            assert_eq!(
                last["client_id"],
                if retry { "report-text" } else { "report" }
            );
            assert_eq!(last["item_list"][0]["text_item"]["text"], "Balance 14");
        }
    }
}

pub(crate) fn decode_view(c: &Capture) -> Vec<u8> {
    let key = c.messages[0]["item_list"][0]["image_item"]["aeskey"]
        .as_str()
        .unwrap();
    WeixinProvider::decrypt_aes_128_ecb(&c.ciphertext[0], key, "report").unwrap()
}
