(function (root, factory) {
  const api = factory();
  if (typeof module === "object" && module.exports) module.exports = api;
  if (root) root.OnethyDesktopActions = api;
})(typeof globalThis !== "undefined" ? globalThis : this, function () {
  async function exportSessionMarkdown(fetchImpl, apiBase, sessionId) {
    const response = await fetchImpl(`${apiBase}/api/experimental/session/${encodeURIComponent(sessionId)}/export?format=markdown`);
    if (!response.ok) throw new Error(`Export failed: HTTP ${response.status}`);
    return response.text();
  }
  async function importSession(fetchImpl, apiBase, payload) {
    const response = await fetchImpl(`${apiBase}/api/experimental/session/import`, {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify(payload),
    });
    if (!response.ok) throw new Error(`Import failed: HTTP ${response.status}`);
    return response.json();
  }
  return { exportSessionMarkdown, importSession };
});
