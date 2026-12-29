(function (root, factory) {
  const api = factory();
  if (typeof module === "object" && module.exports) module.exports = api;
  if (root) root.OnethyVoiceSignaling = api;
})(typeof globalThis !== "undefined" ? globalThis : this, function () {
  async function negotiateRealtimeVoice({ peer, api, sessionConfig, waitForIce = true }) {
    if (!peer || typeof peer.createOffer !== "function") throw new Error("WebRTC peer unavailable");
    const offer = await peer.createOffer();
    await peer.setLocalDescription(offer);
    if (waitForIce && peer.iceGatheringState !== "complete") {
      await new Promise((resolve, reject) => {
        const cleanup = () => {
          clearTimeout(timeout);
          peer.removeEventListener?.("icegatheringstatechange", onChange);
        };
        const onChange = () => {
          if (peer.iceGatheringState === "complete") {
            cleanup();
            resolve();
          }
        };
        const timeout = setTimeout(() => {
          cleanup();
          reject(new Error("Timed out gathering WebRTC ICE candidates"));
        }, 10000);
        peer.addEventListener("icegatheringstatechange", onChange);
        onChange();
      });
    }
    const sdp = peer.localDescription && peer.localDescription.sdp;
    if (!sdp) throw new Error("WebRTC did not produce a local SDP offer");
    const response = await api("/api/experimental/voice/session", {
      method: "POST",
      body: JSON.stringify({
        model: "gpt-4o-realtime-preview",
        transport: { type: "webrtc", sdp },
        session: sessionConfig || {
          modalities: ["audio", "text"],
          voice: "alloy",
          input_audio_format: "pcm16",
          output_audio_format: "pcm16",
        },
      }),
    });
    const transport = response && ((response.data && response.data.transport) || response.transport);
    if (!transport || !transport.sdp) throw new Error("Voice server did not return SDP answer");
    await peer.setRemoteDescription({ type: "answer", sdp: transport.sdp });
    if (peer.signalingState !== "stable") throw new Error(`WebRTC signaling did not stabilize (${peer.signalingState})`);
    return { transport: "webrtc", sdp: transport.sdp };
  }
  return { negotiateRealtimeVoice };
});
