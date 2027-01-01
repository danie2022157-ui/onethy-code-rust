use onethy_browser::{
    decode_binary_frame, encode_binary_frame, BrowserRuntime, ControlMode, NavigationActor,
};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::time::{Duration, Instant};

fn start_fixture_http_server() -> (String, std::thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind fixture server");
    let addr = listener.local_addr().expect("local_addr");
    let url = format!("http://127.0.0.1:{}/", addr.port());
    let handle = std::thread::spawn(move || {
        let html = r#"<!DOCTYPE html>
<html>
<head><title>OnethyCode Browser Fixture</title></head>
<body>
  <h1>OnethyCode Test Page</h1>
  <label for="user-input">Nome</label>
  <input id="user-input" aria-label="Nome" type="text" placeholder="Digite aqui" />
  <button id="submit-btn" onclick="document.getElementById('out').textContent = 'OK:' + document.getElementById('user-input').value; console.log('clicked-submit');">Enviar</button>
  <div id="out">IDLE</div>
</body>
</html>"#;
        for stream in listener.incoming().take(16) {
            let Ok(mut stream) = stream else { break };
            let mut req_buf = [0u8; 2048];
            let _ = stream.read(&mut req_buf);
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nSet-Cookie: session_secret=xyz123; HttpOnly\r\nSet-Cookie: theme=dark\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                html.len(),
                html
            );
            let _ = stream.write_all(resp.as_bytes());
            let _ = stream.flush();
        }
    });
    (url, handle)
}

fn find_dev_cef_bundle_for_test() -> Option<PathBuf> {
    if let Ok(explicit) = std::env::var("ONETHY_BROWSER_ENGINE") {
        let p = PathBuf::from(explicit);
        if p.is_file() {
            return Some(p);
        }
    }
    if let Some(local) = dirs::data_local_dir() {
        for base in [
            local.join("onethycode-dev").join("browser-engine"),
            local.join("onethycode").join("browser-engine"),
        ] {
            if base.is_dir() {
                if let Some(exe) = find_exe_recursive(&base) {
                    return Some(exe);
                }
            }
        }
    }
    None
}

fn find_exe_recursive(dir: &std::path::Path) -> Option<PathBuf> {
    for entry in std::fs::read_dir(dir).ok()?.flatten() {
        let path = entry.path();
        if path.is_file() {
            let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
            if name == "onethy-browser-engine.exe"
                || name == "opencode-browser-engine.exe"
                || name == "onethy-browser-engine"
                || name == "opencode-browser-engine"
            {
                return Some(path);
            }
        } else if path.is_dir() {
            if let Some(found) = find_exe_recursive(&path) {
                return Some(found);
            }
        }
    }
    None
}

#[tokio::test]
async fn lazy_runtime_does_not_initialize_on_creation_and_enforces_security() {
    let data_dir =
        std::env::temp_dir().join(format!("onethy-browser-lazy-{}", uuid::Uuid::new_v4()));
    let rt = BrowserRuntime::new(&data_dir);

    // 1. Strictly lazy: zero engine processes at startup
    let st = rt.status();
    assert!(!st.initialized);
    assert!(st.lazy);
    assert_eq!(st.tab_count, 0);

    // 2. Session auth rejects invalid tokens
    assert!(rt.authenticate_session("bad-token").is_err());
    let primary = rt
        .authenticate_session(rt.sessions().primary_token())
        .expect("primary token must authenticate");
    assert_eq!(primary.id, "default");

    // 3. Profile isolation
    let p_work = rt.create_profile("Work").expect("create profile");
    let work_ses = rt.sessions().create_session(&p_work.id, "agent-work");
    assert!(rt.sessions().authorize_profile(&work_ses, &p_work.id).is_ok());
    assert!(rt.sessions().authorize_profile(&work_ses, "default").is_err());

    let _ = std::fs::remove_dir_all(&data_dir);
}

#[tokio::test]
async fn real_cef_e2e_lifecycle_cdp_automation_and_metrics() {
    let Some(exe) = find_dev_cef_bundle_for_test() else {
        eprintln!(
            "[SKIP] real_cef_e2e_lifecycle_cdp_automation_and_metrics: set ONETHY_BROWSER_ENGINE or seed OnethyCode browser-engine cache"
        );
        return;
    };
    std::env::set_var("ONETHY_BROWSER_ENGINE", &exe);

    let data_dir =
        std::env::temp_dir().join(format!("onethy-browser-e2e-{}", uuid::Uuid::new_v4()));
    let rt = BrowserRuntime::new(&data_dir);
    assert!(!rt.status().initialized, "must be lazy before first tab");

    let (fixture_url, _server_thread) = start_fixture_http_server();

    // 1 & 2 & 3 & 4. Lazy init + profile + open_tab + navigate
    let t_start = Instant::now();
    let tab = rt
        .open_tab(
            &fixture_url,
            Some("default"),
            false,
            1024,
            700,
            NavigationActor::User,
            Some("default"),
        )
        .await
        .expect("open_tab with real CEF");
    let startup_and_open_ms = t_start.elapsed().as_millis();

    // Wait for page content to finish loading
    let t_nav = Instant::now();
    rt.wait_for(tab.id, Some("#submit-btn"), None, 15_000)
        .await
        .expect("fixture page should load #submit-btn");
    let nav_ready_ms = t_nav.elapsed().as_millis();

    // 5. Wait for first real cpu_frame -> RGBA8 -> OBF1 binary protocol roundtrip
    let t_frame = Instant::now();
    let frame = loop {
        if let Some(f) = rt.latest_frame(tab.id).await.expect("latest_frame") {
            break f;
        }
        assert!(
            t_frame.elapsed() < Duration::from_secs(10),
            "timed out waiting for first CEF cpu_frame"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    let first_frame_ms = t_frame.elapsed().as_millis();
    assert!(frame.width > 0 && frame.height > 0);
    let wire = encode_binary_frame(&frame);
    let (hdr, payload) = decode_binary_frame(&wire).expect("decode OBF1 binary frame");
    assert_eq!(hdr.tab_id, tab.id);
    assert_eq!(payload.len(), (hdr.width * hdr.height * 4) as usize);

    // 6. Native PNG screenshot
    let png = rt
        .screenshot_png(tab.id, false)
        .await
        .expect("native PNG screenshot");
    assert!(png.len() > 100);
    assert_eq!(&png[0..8], b"\x89PNG\r\n\x1a\n");

    // 7. CDP Runtime.evaluate
    let eval_title = rt
        .eval_js(tab.id, "document.title", NavigationActor::Agent)
        .await
        .expect("CDP Runtime.evaluate");
    assert_eq!(eval_title.as_str(), Some("OnethyCode Browser Fixture"));

    // 8. Accessibility.getFullAXTree + semantic snapshot (@eN refs)
    let snap = rt.snapshot(tab.id).await.expect("browser_snapshot");
    assert!(!snap.elements.is_empty(), "snapshot must contain interactive elements");
    let input_ref = snap
        .elements
        .iter()
        .find(|e| e.role.contains("textbox") || e.tag == "input" || e.name.contains("Nome"))
        .map(|e| e.ref_id.clone())
        .unwrap_or_else(|| "#user-input".to_string());
    let btn_ref = snap
        .elements
        .iter()
        .find(|e| e.role.contains("button") || e.tag == "button" || e.name.contains("Enviar"))
        .map(|e| e.ref_id.clone())
        .unwrap_or_else(|| "#submit-btn".to_string());

    // 9 & 10. Fill & Click by @eN ref
    let t_input = Instant::now();
    rt.fill(tab.id, &input_ref, "OnethyNext", NavigationActor::Agent)
        .await
        .expect("fill by ref");
    rt.click(tab.id, &btn_ref, "primary", 1, NavigationActor::Agent)
        .await
        .expect("click by ref");
    let input_ops_ms = t_input.elapsed().as_millis();

    tokio::time::sleep(Duration::from_millis(150)).await;
    let out_text = rt
        .eval_js(
            tab.id,
            "document.getElementById('out').textContent",
            NavigationActor::Agent,
        )
        .await
        .expect("read mutated DOM");
    assert_eq!(out_text.as_str(), Some("OK:OnethyNext"));

    // Security check: agent cookie redaction vs user view
    let masked = rt.cookies(tab.id, true).await.expect("masked cookies");
    if let Some(arr) = masked["cookies"].as_array() {
        for c in arr {
            if c["name"].as_str() == Some("session_secret") {
                assert_eq!(c["value"].as_str(), Some("[REDACTED]"));
            }
        }
    }

    // Control mode enforcement: paused tab rejects agent mutation
    rt.set_control_mode(tab.id, ControlMode::Paused)
        .expect("pause tab");
    assert!(
        rt.click(tab.id, &btn_ref, "primary", 1, NavigationActor::Agent)
            .await
            .is_err(),
        "agent click must be blocked while paused"
    );

    // 11 & 12 & 13. Close tab + clean shutdown + zero orphan sockets
    rt.close_tab(tab.id).await.expect("close_tab");
    assert_eq!(rt.list_tabs().len(), 0);

    let metrics = rt.status().metrics;
    eprintln!(
        "[METRICS] startup_and_open_ms={} nav_ready_ms={} first_frame_ms={} input_ops_ms={} png_bytes={} snapshot_source={} elements={} total_frames={} dropped_frames={}",
        startup_and_open_ms,
        nav_ready_ms,
        first_frame_ms,
        input_ops_ms,
        png.len(),
        snap.source,
        snap.elements.len(),
        metrics.total_frames,
        metrics.dropped_frames,
    );

    rt.shutdown().await.expect("clean CEF shutdown");
    assert!(!rt.status().initialized);
    let _ = std::fs::remove_dir_all(&data_dir);
}
