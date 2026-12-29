const test = require("node:test");
const assert = require("node:assert/strict");
const { negotiateRealtimeVoice } = require("./voice_signaling.js");

function fakePeer({ answerState = "stable", ice = "complete" } = {}) {
  const calls = [];
  let ready;
  const listenerReady = new Promise((resolve) => { ready = resolve; });
  return {
    calls,
    iceGatheringState: ice,
    signalingState: "have-local-offer",
    localDescription: null,
    async createOffer() { calls.push("createOffer"); return { type: "offer", sdp: "offer-sdp" }; },
    async setLocalDescription(offer) { calls.push(["setLocalDescription", offer.sdp]); this.localDescription = offer; },
    async setRemoteDescription(answer) { calls.push(["setRemoteDescription", answer]); this.signalingState = answerState; },
    listenerReady,
    addEventListener(name, callback) { this.listener = callback; ready(); },
  };
}

test("posts gathered offer SDP and applies returned answer", async () => {
  const peer = fakePeer();
  let request;
  const result = await negotiateRealtimeVoice({
    peer,
    api: async (path, options) => {
      request = { path, body: JSON.parse(options.body) };
      return { data: { transport: { type: "webrtc", sdp: "answer-sdp" } } };
    },
  });
  assert.equal(request.path, "/api/experimental/voice/session");
  assert.equal(request.body.transport.type, "webrtc");
  assert.equal(request.body.transport.sdp, "offer-sdp");
  assert.deepEqual(peer.calls.at(-1), ["setRemoteDescription", { type: "answer", sdp: "answer-sdp" }]);
  assert.deepEqual(result, { transport: "webrtc", sdp: "answer-sdp" });
});

test("waits for ICE gathering before posting offer", async () => {
  const peer = fakePeer({ ice: "gathering" });
  let posted = false;
  const promise = negotiateRealtimeVoice({
    peer,
    api: async (_path, options) => {
      posted = true;
      assert.equal(JSON.parse(options.body).transport.sdp, "offer-sdp");
      return { transport: { sdp: "answer-sdp" } };
    },
  });
  await peer.listenerReady;
  assert.equal(posted, false);
  peer.iceGatheringState = "complete";
  peer.listener();
  await promise;
  assert.equal(posted, true);
});

test("rejects a missing SDP answer", async () => {
  await assert.rejects(
    negotiateRealtimeVoice({ peer: fakePeer(), api: async () => ({ data: { transport: {} } }) }),
    /did not return SDP answer/,
  );
});

test("rejects signaling that did not reach stable state", async () => {
  await assert.rejects(
    negotiateRealtimeVoice({
      peer: fakePeer({ answerState: "have-local-offer" }),
      api: async () => ({ transport: { sdp: "answer-sdp" } }),
    }),
    /did not stabilize/,
  );
});
