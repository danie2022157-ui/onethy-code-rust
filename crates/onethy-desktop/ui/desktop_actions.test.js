const test = require("node:test");
const assert = require("node:assert/strict");
const { exportSessionMarkdown, importSession } = require("./desktop_actions.js");

test("exports a session as markdown through the V2 export route", async () => {
  let requested;
  const result = await exportSessionMarkdown(async (url) => {
    requested = url;
    return { ok: true, text: async () => "# Session\n" };
  }, "http://localhost:4097", "ses/test");
  assert.equal(requested, "http://localhost:4097/api/experimental/session/ses%2Ftest/export?format=markdown");
  assert.equal(result, "# Session\n");
});

test("imports a JSON session through the V2 import endpoint", async () => {
  let request;
  const payload = { session: { id: "old-session" }, messages: [] };
  const result = await importSession(async (url, options) => {
    request = { url, options };
    return { ok: true, json: async () => ({ data: { id: "new-session" } }) };
  }, "http://localhost:4097", payload);
  assert.equal(request.url, "http://localhost:4097/api/experimental/session/import");
  assert.equal(request.options.method, "POST");
  assert.deepEqual(JSON.parse(request.options.body), payload);
  assert.equal(result.data.id, "new-session");
});

test("reports import endpoint errors", async () => {
  await assert.rejects(
    importSession(async () => ({ ok: false, status: 400 }), "http://localhost", {}),
    /Import failed: HTTP 400/,
  );
});

test("reports export endpoint errors", async () => {
  await assert.rejects(
    exportSessionMarkdown(async () => ({ ok: false, status: 404 }), "http://localhost", "missing"),
    /Export failed: HTTP 404/,
  );
});
