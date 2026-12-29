use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use serde_json::{json, Value};
use std::time::Duration;

pub async fn transcribe_audio_base64(
    audio_base64: &str,
    mime: &str,
    language: Option<&str>,
    api_key: &str,
    endpoint_url: &str,
    model: &str,
) -> Result<Value, String> {
    let bytes = STANDARD
        .decode(audio_base64.trim())
        .map_err(|e| format!("invalid base64 audio: {e}"))?;
    if bytes.is_empty() {
        return Err("audio payload is empty".to_string());
    }
    if bytes.len() > 25 * 1024 * 1024 {
        return Err("audio payload exceeds 25 MiB limit".to_string());
    }

    let ext = match mime.to_ascii_lowercase().as_str() {
        m if m.contains("wav") => "wav",
        m if m.contains("mp3") || m.contains("mpeg") => "mp3",
        m if m.contains("ogg") => "ogg",
        m if m.contains("m4a") => "m4a",
        _ => "webm",
    };

    // Build multipart/form-data body manually so reqwest needs no extra multipart feature.
    let boundary = format!("----OnethyVoice{}", uuid::Uuid::new_v4().simple());
    let mut body = Vec::with_capacity(bytes.len() + 512);
    body.extend_from_slice(
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"model\"\r\n\r\n{model}\r\n"
        )
        .as_bytes(),
    );
    if let Some(lang) = language.filter(|s| !s.trim().is_empty()) {
        body.extend_from_slice(
            format!(
                "--{boundary}\r\nContent-Disposition: form-data; name=\"language\"\r\n\r\n{}\r\n",
                lang.trim()
            )
            .as_bytes(),
        );
    }
    body.extend_from_slice(
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"audio.{ext}\"\r\nContent-Type: {mime}\r\n\r\n"
        )
        .as_bytes(),
    );
    body.extend_from_slice(&bytes);
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());

    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(60))
        .build()
        .map_err(|e| e.to_string())?;
    let resp = client
        .post(endpoint_url)
        .bearer_auth(api_key)
        .header(
            reqwest::header::CONTENT_TYPE,
            format!("multipart/form-data; boundary={boundary}"),
        )
        .body(body)
        .send()
        .await
        .map_err(|e| format!("voice transcription HTTP error: {e}"))?;
    let status = resp.status();
    let text = resp.text().await.unwrap_or_default();
    if !status.is_success() {
        return Err(format!("transcription API returned {status}: {text}"));
    }
    let parsed: Value = serde_json::from_str(&text).unwrap_or_else(|_| json!({ "text": text }));
    Ok(json!({
        "text": parsed["text"].as_str().unwrap_or("").trim(),
        "model": model,
    }))
}
