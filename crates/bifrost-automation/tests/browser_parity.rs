//! Set BIFROST_TEST_CHROMIUM to a full Chrome / Chromium binary to run.
//! Uses an ephemeral profile and loopback site, never attaches to a user tab.
use bifrost_automation::{
    browser::{discovery::build_managed_launch_args, BrowserService},
    computer::{ScreenshotFrame, ScreenshotOutput},
    config::AutomationConfig,
    policy::{AbortSwitch, AutomationScope},
};
use serde_json::{json, Value};
use std::{
    process::{Child, Command, Stdio},
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
};

struct Browser(Child);
impl Drop for Browser {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[tokio::test]
async fn chromium_background_input_dialog_and_tab_ownership() {
    run_chromium(false).await;
}

#[tokio::test]
async fn chromium_targeting_regressions() {
    run_chromium(true).await;
}

async fn run_chromium(targeting: bool) {
    let Some(binary) = std::env::var_os("BIFROST_TEST_CHROMIUM") else {
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/", listener.local_addr().unwrap());
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            tokio::spawn(async move {
                let mut buf = [0; 4096];
                if stream.read(&mut buf).await.unwrap_or(0) == 0 {
                    return;
                }
                let _ = stream
                    .write_all(
                        br#"HTTP/1.0 200 OK
Content-Type: text/html; charset=utf-8
Connection: close

<!doctype html><title>Parity</title>
<input id="field"><input readonly id="locked" value="fixed">
<button id="count" onclick="this.textContent=1+Number(this.textContent)">0</button>
<button id="ask" onclick="this.textContent=prompt('Name')">Name</button>
<div contenteditable id="rich">prefix <b>word</b> suffix</div>
<iframe id="frame" style="position:absolute;top:190px;left:0;height:90px" srcdoc="<body>small</body>"></iframe>
<style>#menu {position:absolute;left:364px;top:110px;width:80px;height:40px}
#menu span {display:none} #menu:hover span {display:block}</style>
<input id="slider" type="range" value="50" style="position:absolute;left:100px;top:110px;margin:0;width:200px;height:20px">
<div id="menu">Menu<span>Details</span></div>
<div style="height:1600px"></div>"#,
                    )
                    .await;
            });
        }
    });
    let profile = dir.path().join("chrome");
    let mut browser = Browser(
        Command::new(binary)
            .args(["--disable-sync", "--disable-extensions"])
            .args(build_managed_launch_args(0, &profile, None, true, None))
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let mut cfg = AutomationConfig::default();
    cfg.browser_use.cdp_endpoint = Some(
        tokio::time::timeout(Duration::from_secs(12), async {
            loop {
                assert!(
                    browser.0.try_wait().unwrap().is_none(),
                    "Chromium exited early"
                );
                if let Some(port) = std::fs::read_to_string(profile.join("DevToolsActivePort"))
                    .ok()
                    .and_then(|s| s.lines().next()?.parse::<u16>().ok())
                {
                    break format!("http://127.0.0.1:{port}");
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .expect("DevToolsActivePort"),
    );
    let svc = BrowserService::new(AbortSwitch::new());
    let run = |op: &'static str, args: Value| {
        let (svc, cfg, dir) = (&svc, &cfg, dir.path());
        async move {
            svc.execute_command(op, &args, AutomationScope::Control, cfg, dir, None)
                .await
        }
    };
    let tabs = run("tabs", json!({})).await.unwrap();
    let id = tabs["tabs"][0]["id"].as_str().unwrap();
    let action = |op, mut args: Value| {
        args["tab_id"] = json!(id);
        run(op, args)
    };
    let read = |js: &'static str| async move {
        action("eval", json!({"expression":js})).await.unwrap()["result"].clone()
    };
    action("navigate", json!({"url":url})).await.unwrap();
    action("claim_tab", json!({})).await.unwrap();
    if targeting {
        read(r#"(() => {
          document.body.innerHTML = '<div id="host"></div><textarea id="editor"></textarea><div style="height:2000px"></div>';
          const outer = host.attachShadow({mode:'closed'});
          outer.innerHTML = '<div></div>';
          const root = outer.firstChild.attachShadow({mode:'open'});
          root.innerHTML = '<button id="target">target</button><button id="other">other</button><button id="cover" style="position:absolute;inset:0;width:300px;height:70px">cover</button>';
          window.uncover = () => root.lastChild.remove();
          window.hits = [];
          for(const event of ['click','mousemove','drop']) root.addEventListener(event,e=>hits.push(event+':'+e.target.id));
        })()"#).await;
        let covered = action(
            "click",
            json!({"selector":"#target","action_timeout_ms":100}),
        )
        .await;
        let err = covered.unwrap_err();
        assert_eq!(err.error_code(), "ELEMENT_OCCLUDED", "{err}");
        assert_eq!(read("hits").await, json!([]));
        read("uncover()").await;
        action("click", json!({"selector":"#target"}))
            .await
            .unwrap();
        assert_eq!(read("hits.at(-1)").await, "click:target");
        let tmp = run("open_tab", json!({"url":url})).await.unwrap();
        run("activate_tab", json!({"tab_id":tmp["id"]}))
            .await
            .unwrap();
        read("hits.length=0").await;
        action("hover", json!({"selector":"#target"}))
            .await
            .unwrap();
        assert_eq!(read("hits.at(-1)").await, "mousemove:target");
        action(
            "drag",
            json!({"from_selector":"#target","to_selector":"#other"}),
        )
        .await
        .unwrap();
        assert_eq!(read("hits.includes('drop:other')").await, true);
        action("activate_tab", json!({})).await.unwrap();
        read("setTimeout(()=>{const h=document.body.appendChild(document.createElement('div'));h.attachShadow({mode:'closed'}).innerHTML='<button id=late>late</button>'},120)").await;
        action(
            "wait_for",
            json!({"selector":"#late","timeout_ms":1500,"interval_ms":25}),
        )
        .await
        .unwrap();
        // A large list must not silently lose components beyond an ordinal limit.
        read("for(let i=0;i<260;i++){let h=document.body.appendChild(document.createElement('div'));h.attachShadow({mode:'closed'}).innerHTML='<span id=row'+i+'>row</span>'}").await;
        action("wait_for", json!({"selector":"#row259","timeout_ms":3000}))
            .await
            .unwrap();
        let text = action(
            "type_text",
            json!({"selector":"#editor","text":"A@你👋\r\n","dispatch_key_events":true}),
        )
        .await
        .unwrap();
        assert_eq!(text["dispatched_events"], 5);
        assert_eq!(read("editor.value").await, "A@你👋\n");
        read("editor.onkeydown=()=>alert('stop')").await;
        let partial = action(
            "type_text",
            json!({"text":"abc","dispatch_key_events":true}),
        )
        .await
        .unwrap();
        assert_eq!(partial["status"], "partial");
        assert_eq!(partial["pending_dialog"]["message"], "stop");
        assert!(partial["typed_chars"].as_u64().unwrap() < 3);
        action("handle_dialog", json!({"accept":true}))
            .await
            .unwrap();
        for dpr in [1, 2] {
            action(
                "set_viewport",
                json!({"width":800,"height":600,"device_scale_factor":dpr}),
            )
            .await
            .unwrap();
            read("document.body.innerHTML='<div style=height:2200px></div><button id=aim style=position:absolute;left:40px;top:480px;width:80px;height:40px>aim</button>';aim.onclick=()=>aim.textContent='hit';scrollTo(0,400)").await;
            for full in [false, true] {
                let shot=action("screenshot",json!({"full_page":full,"region":{"x":40,"y":if full {480}else{80},"width":80,"height":40}})).await.unwrap();
                assert_eq!(
                    shot["coordinate_space"],
                    if full { "css_document" } else { "css_viewport" }
                );
                assert_eq!(shot["scroll_y"], 400.0);
                assert_eq!(shot["width"], 80 * dpr);
                let shot: ScreenshotOutput = serde_json::from_value(shot).unwrap();
                let frame = ScreenshotFrame::from_output(&shot).unwrap();
                let (x, y) = frame.map_image_point(
                    frame.image_width as f64 / 2.,
                    frame.image_height as f64 / 2.,
                );
                assert_eq!((x, y), (80., 100.));
                read("aim.textContent='aim'").await;
                action("click", json!({"x":x,"y":y})).await.unwrap();
                assert_eq!(read("aim.textContent").await, "hit");
            }
        }
        return;
    }
    for selector in ["#locked", "#count"] {
        assert!(
            action("set_value", json!({"selector":selector,"value":"bad"}))
                .await
                .is_err()
        );
    }
    assert_eq!(read("locked.value").await, "fixed");
    action(
        "set_value",
        json!({"selector":"#field","value":"甲 CUA 乙 CUA 丙"}),
    )
    .await
    .unwrap();
    assert!(
        action("select_text", json!({"selector":"#field","text":"CUA"}))
            .await
            .is_err()
    );
    action(
        "select_text",
        json!({"selector":"#field","text":"CUA","prefix":"乙 ","suffix":" 丙"}),
    )
    .await
    .unwrap();
    action("type_text", json!({"text":"✅"})).await.unwrap();
    assert_eq!(read("field.value").await, "甲 CUA 乙 ✅ 丙");
    action(
        "select_text",
        json!({"selector":"#rich","text":"word","selection_type":"cursor_after"}),
    )
    .await
    .unwrap();
    action("type_text", json!({"text":"!"})).await.unwrap();
    assert_eq!(read("rich.textContent").await, "prefix word! suffix");
    let before = action("state", json!({"include_snapshot":true}))
        .await
        .unwrap();
    assert!(before["element_count"].as_u64().unwrap() > 0);
    let click = action("click", json!({"selector":"#ask"}));
    let result = tokio::time::timeout(Duration::from_secs(4), click)
        .await
        .expect("click blocked by dialog")
        .unwrap();
    assert_eq!(result["pending_dialog"]["message"], "Name");
    tokio::time::timeout(Duration::from_secs(3), async {
        let modal = action(
            "state",
            json!({"include_screenshot":true,"include_snapshot":true}),
        )
        .await
        .unwrap();
        assert_eq!(modal["pending_dialog"]["message"], "Name");
        assert_eq!(modal["is_diff"], false);
        assert_eq!(modal["snapshot"], before["snapshot"]);
        assert_eq!(modal["ax_text"], before["ax_text"]);
        assert!(modal.get("screenshot").is_none());
        assert!(action("click", json!({"selector":"#count"})).await.is_err());
    })
    .await
    .expect("pending dialog blocked observation or further input");
    action(
        "handle_dialog",
        json!({"accept":true,"prompt_text":"accepted"}),
    )
    .await
    .unwrap();
    assert_eq!(read("ask.innerText").await, "accepted");
    let wheel = json!({"x":50,"y":210,"direction":"down","amount":100});
    action("scroll", wheel.clone()).await.unwrap();
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert_eq!(read("scrollY").await, 100);
    read("scrollTo(0,0)").await;
    let temp = run("open_tab", json!({"url":url})).await.unwrap();
    run("activate_tab", json!({"tab_id":temp["id"]}))
        .await
        .unwrap();
    assert_eq!(read("document.visibilityState").await, "hidden");
    let menu = action("hover", json!({"selector":"#menu"})).await.unwrap();
    assert_eq!(
        read("getComputedStyle(menu.firstElementChild).display").await,
        "none"
    );
    assert_eq!(menu["status"], "partial");
    assert_eq!(menu["hovered"]["css_hover"], "unsupported");
    assert_eq!(read("document.visibilityState").await, "hidden");
    let drag = json!({"from_x":200,"from_y":120,"to_x":270,"to_y":120,"steps":6,"duration_ms":90});
    let hidden_drag = action("drag", drag.clone()).await.unwrap();
    assert_eq!(
        read("[slider.valueAsNumber,document.visibilityState]").await,
        json!([50, "hidden"])
    );
    for op in ["hover", "click"] {
        action(op, json!({"selector":"#count"})).await.unwrap();
        assert_eq!(read("document.visibilityState").await, "hidden");
    }
    assert_eq!(read("count.innerText").await, "1");
    // Hover inside an open shadow root within an iframe. Verify both
    // the event's realm and the coordinates seen by the actual descendant.
    read(
        r#"(() => {
      const doc = frame.contentDocument;
      const host = doc.body.appendChild(doc.createElement('div'));
      host.style = 'position:fixed;inset:0';
      const root = host.attachShadow({mode:'open'});
      root.innerHTML = '<button style="position:fixed;inset:0">deep</button>';
      window.moves = [];
      for (const name of ['pointermove', 'mousemove']) {
        root.firstChild.addEventListener(name, e => moves.push([name, e.clientX, e.clientY,
          e.view === doc.defaultView, e instanceof doc.defaultView.MouseEvent]));
      }
    })()"#,
    )
    .await;
    action("hover", json!({"x":50,"y":210})).await.unwrap();
    assert_eq!(
        read("moves").await,
        json!([
            ["pointermove", 48, 18, true, true],
            ["mousemove", 48, 18, true, true]
        ])
    );
    assert_eq!(read("document.visibilityState").await, "hidden");
    read("frame.contentDocument.body.lastElementChild.remove()").await;
    read("frame.contentDocument.body.style.height='800px'").await;
    let result = action("scroll", wheel.clone()).await.unwrap();
    assert_eq!(result["scrolled"]["moved"], true);
    assert_eq!(
        read("[frame.contentWindow.scrollY, scrollY]").await,
        json!([100, 0])
    );
    read("frame.contentDocument.body.style.height='auto'").await;
    action("scroll", wheel).await.unwrap();
    assert_eq!(
        read("[scrollY,document.visibilityState]").await,
        json!([100, "hidden"])
    );
    let shot = action("screenshot", json!({})).await.unwrap();
    assert!(shot["data_base64"].as_str().unwrap().len() > 100);
    assert_eq!(read("document.visibilityState").await, "hidden");
    let fin = run("finalize_tabs", json!({})).await.unwrap();
    assert_eq!(fin["closed"], json!([temp["id"]]));
    assert_eq!(fin["released"], json!([id]));
    assert_eq!(read("field.value").await, "甲 CUA 乙 ✅ 丙");
    action("activate_tab", json!({})).await.unwrap();
    read("scrollTo(0,0)").await;
    let active = action("hover", json!({"selector":"#menu"})).await.unwrap();
    assert!(active.get("warning").is_none());
    assert_eq!(
        read("getComputedStyle(menu.firstElementChild).display").await,
        "block"
    );
    let visible_drag = action("drag", drag).await.unwrap();
    assert_eq!(visible_drag["dragged"]["method"], "cdp_input");
    assert!(visible_drag.get("warning").is_none());
    assert!(read("slider.valueAsNumber").await.as_u64().unwrap() > 70);
    assert_eq!(hidden_drag["status"], "partial", "{hidden_drag}");
    assert_eq!(hidden_drag["dragged"]["native_drag"], "unsupported");
}
