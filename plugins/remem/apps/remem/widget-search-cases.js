"use strict";

const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const test = require("node:test");
const vm = require("node:vm");

function widget() {
  const nodes = new Map();
  const document = {
    getElementById(id) {
      if (!nodes.has(id)) nodes.set(id, {
        value: "", innerHTML: "", textContent: "", handlers: {},
        addEventListener(type, callback) { this.handlers[type] = callback; }
      });
      return nodes.get(id);
    },
    querySelectorAll() { return []; },
    addEventListener() {}
  };
  const pending = new Map();
  const fetch = (route) => new Promise((resolve, reject) => {
    const url = new URL(route, "http://remem.test");
    if (url.pathname === "/api/search") {
      pending.set(url.searchParams.get("query"), {
        succeed(rows) { resolve({ ok: true, json: async () => ({ data: rows }) }); },
        fail(message) { reject(new Error(message)); }
      });
    }
    // Dashboard startup requests stay pending; this test only drives Search.
  });
  const source = fs.readFileSync(path.join(__dirname, "public", "widget.js"), "utf8");
  vm.runInNewContext(source, {
    document, window: { addEventListener() {} }, fetch, URLSearchParams,
    SessionLabels: { init() {}, addFilters() {} }
  });
  const node = (id) => document.getElementById(id);
  return {
    node, pending,
    submit(query, key) {
      node("search-query").value = query;
      return key ? node("search-query").handlers.keydown({ key })
        : node("search-button").handlers.click();
    }
  };
}

for (const late of ["success", "error"]) {
  test(`search keeps the latest results after a late ${late}`, async () => {
    const app = widget();
    const first = app.submit("first");
    const second = app.submit("second");
    app.pending.get("second").succeed([{ id: 2, title: "Second result" }]);
    await second;
    if (late === "success") app.pending.get("first").succeed([]);
    else app.pending.get("first").fail("Old request failed");
    await first;
    assert.match(app.node("results").innerHTML, /Second result/);
    assert.equal(app.node("result-count").textContent, "1");
  });
}

test("Enter shows the latest search error and clears the previous count", async () => {
  const app = widget();
  const first = app.submit("first");
  app.pending.get("first").succeed([{ id: 1, title: "First result" }]);
  await first;
  const second = app.submit("second", "Enter");
  app.pending.get("second").fail("Search unavailable");
  await second;
  assert.match(app.node("results").innerHTML, /Search unavailable/);
  assert.equal(app.node("result-count").textContent, "0");
});
