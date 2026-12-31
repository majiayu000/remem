"use strict";

const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const test = require("node:test");
const vm = require("node:vm");

function widget(snapshot, requests = [], responses = {}) {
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
  const details = new Map();
  const fetch = (route) => new Promise((resolve, reject) => {
    const url = new URL(route, "http://remem.test");
    requests.push(url);
    if (Object.hasOwn(responses, url.pathname)) return resolve(responses[url.pathname]);
    if (url.pathname === "/api/search") {
      pending.set(url.searchParams.get("query"), {
        succeed(rows, raw_hits = []) { resolve({ ok: true, json: async () => ({ data: rows, raw_hits }) }); },
        fail(message) { reject(new Error(message)); }
      });
    } else if (url.pathname === "/api/memory") {
      details.set(url.searchParams.get("id"), {
        succeed(item) { resolve({ ok: true, json: async () => item }); },
        fail(message) { reject(new Error(message)); }
      });
    } else if (snapshot && ["/api/status", "/api/activity-sessions", "/api/session-stats"].includes(url.pathname)) {
      resolve({ ok: true, json: async () => url.pathname === "/api/status" ? snapshot : { data: [] } });
    }
    // Tests without a snapshot leave dashboard startup pending.
  });
  const source = fs.readFileSync(path.join(__dirname, "public", "widget.js"), "utf8");
  const hostEvents = {};
  vm.runInNewContext(source, {
    document, window: { addEventListener(type, callback) { hostEvents[type] = callback; } }, fetch, URLSearchParams,
    SessionLabels: { init() {}, addFilters() {}, renderItems() {} }
  });
  const node = (id) => document.getElementById(id);
  return {
    node, pending, details,
    dashboard(snapshot) {
      hostEvents.message({ data: { method: "ui/notifications/tool-result", params: { structuredContent: snapshot } } });
    },
    select(id) {
      return node("results").handlers.click({ target: { closest: () => ({ dataset: { id } }) } });
    },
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

for (const late of ["success", "error"]) {
  test(`a late detail ${late} cannot replace a newer selection`, async () => {
    const app = widget();
    const search = app.submit("both");
    app.pending.get("both").succeed([{ id: 1 }, { id: 2 }]);
    await search;
    const first = app.select("1");
    const second = app.select("2");
    app.details.get("2").succeed({
      id: 2, title: "Second detail", memory_type: "note", status: "active", scope: "project", content: "New text"
    });
    await second;
    if (late === "success") app.details.get("1").succeed({ id: 1, title: "First detail" });
    else app.details.get("1").fail("Old detail failed");
    await first;
    assert.match(app.node("detail").innerHTML, /Second detail.*active.*project.*New text/s);
    assert.equal(app.node("detail-type").textContent, "note");
  });
}

test("starting another search clears the selection even when that search fails", async () => {
  const app = widget();
  const search = app.submit("both");
  app.pending.get("both").succeed([{ id: 1 }], [{ id: 9, preview: "Archive preview" }]);
  await search;
  await app.select("raw-9");
  const first = app.select("1");
  const next = app.submit("again", "Enter");
  app.pending.get("again").fail("Search failed");
  await next;
  app.details.get("1").succeed({ id: 1, title: "First detail" });
  await first;
  assert.match(app.node("results").innerHTML, /Search failed/);
  assert.equal(app.node("detail").innerHTML, "");
  assert.equal(app.node("detail-type").textContent, "No selection");
});

test("a raw archive preview supersedes pending details and current failures are visible", async () => {
  const app = widget();
  const search = app.submit("both");
  app.pending.get("both").succeed([{ id: 1 }], [
    { id: 9, role: "user", source: "local", project: "demo", preview: "Archive <preview>" }
  ]);
  await search;
  const first = app.select("1");
  await app.select("raw-9");
  app.details.get("1").fail("Old detail failed");
  await first;
  assert.match(app.node("detail").innerHTML, /user message from raw archive.*user.*local.*demo.*Archive &lt;preview&gt;/s);
  assert.equal(app.details.has("raw-9"), false);
  assert.equal(app.node("detail-type").textContent, "raw archive");
  const second = app.select("1");
  app.details.get("1").fail("Detail <unavailable>");
  await second;
  assert.match(app.node("detail").innerHTML, /Detail &lt;unavailable&gt;/);
  assert.equal(app.node("detail-type").textContent, "No selection");
});

for (const [label, doctor, expected, tone] of [
  ["a failed doctor command", { status: "error", error: "Synthetic CLI failure", checks: [] }, "Health check unavailable", "warn"],
  ["required setup", { status: "setup_required", unavailable: true, fails: 0, warns: 1 }, "Health check unavailable", "warn"],
  ["a missing report", undefined, "Health check unavailable", "warn"],
  ["incomplete counts", { status: "ok", fails: 0 }, "Health check unavailable", "warn"],
  ["inconsistent counts", { status: "fail", fails: 0, warns: 0 }, "Health check unavailable", "warn"],
  ["successful checks", { status: "ok", fails: 0, warns: 0 }, "Healthy", "ok"],
  ["completed checks with warnings", { status: "warn", fails: 0, warns: 2 }, "2 warning(s)", "warn"],
  ["completed checks with failures", { status: "fail", fails: 1, warns: 2 }, "1 failing check(s)", "bad"]
]) {
  test(`dashboard reports ${label}`, () => {
    const app = widget();
    app.dashboard({ doctor });
    assert.equal(app.node("health-pill").textContent, expected);
    assert.equal(app.node("health-pill").className, `pill ${tone}`);
  });
}

test("Refresh shows an unavailable check when the backend could not run doctor", async () => {
  const app = widget({ doctor: { status: "error", error: "Synthetic CLI failure", checks: [] } });
  await app.node("refresh").handlers.click();
  assert.equal(app.node("health-pill").textContent, "Health check unavailable");
  assert.equal(app.node("health-pill").className, "pill warn");
});

test("Refresh preserves the project filter for both session endpoints", async () => {
  const requests = [];
  const app = widget({}, requests);
  for (const project of ["  /demo/A & B  ", ""]) {
    app.node("session-project").value = project;
    requests.length = 0;
    await app.node("refresh").handlers.click();
    const activity = requests.filter((url) => ["/api/activity-sessions", "/api/session-stats"].includes(url.pathname));
    assert.deepEqual(activity.map((url) => [url.pathname, url.searchParams.get("project")]), [
      ["/api/activity-sessions", project.trim() || null],
      ["/api/session-stats", project.trim() || null]
    ]);
  }
});

for (const path of ["/api/activity-sessions", "/api/session-stats"]) {
  test(`an unavailable ${path} leaves a healthy dashboard visible`, async () => {
    const app = widget({
      doctor: { status: "ok", fails: 0, warns: 0 },
      status: { totals: { memories: 7 } },
      runtime: { selected: { source: "fixture", path: "/fixture/remem" } }
    }, [], { [path]: { ok: false, status: 503, json: async () => ({ error: { message: "Activity <unavailable>" } }) } });
    await app.node("refresh").handlers.click();
    assert.equal(app.node("health-pill").textContent, "Healthy");
    assert.match(app.node("runtime-status").innerHTML, /fixture/);
    assert.equal(app.node("count-memories").textContent, 7);
    for (const id of ["session-list", "recent-sessions"]) assert.match(app.node(id).innerHTML, /Activity &lt;unavailable&gt;/);
  });
}

test("a late activity failure cannot replace a newer activity view", async () => {
  let finish;
  const responses = { "/api/activity-sessions": new Promise((resolve) => { finish = resolve; }) };
  const app = widget({ doctor: { status: "ok", fails: 0, warns: 0 } }, [], responses);
  const oldRefresh = app.node("refresh").handlers.click();
  delete responses["/api/activity-sessions"];
  await app.node("refresh").handlers.click();
  finish({ ok: false, status: 503, json: async () => ({ error: { message: "Obsolete failure" } }) });
  await oldRefresh;
  assert.equal(app.node("health-pill").textContent, "Healthy");
  for (const id of ["session-list", "recent-sessions"]) assert.doesNotMatch(app.node(id).innerHTML, /Obsolete failure/);
});

test("a status failure does not mark the successful session request as failed", async () => {
  const app = widget({}, [], { "/api/status": { ok: false, status: 503, json: async () => ({ error: { message: "Status unavailable" } }) } });
  await app.node("refresh").handlers.click();
  assert.equal(app.node("health-pill").textContent, "Error");
  assert.match(app.node("runtime-status").innerHTML, /Status unavailable/);
  assert.equal(app.node("activity-sessions").textContent, 0);
  assert.doesNotMatch(app.node("session-list").innerHTML, /Status unavailable/);
});

test("status can render before the session list is ready", async () => {
  let finish;
  const app = widget({ doctor: { status: "ok", fails: 0, warns: 0 } }, [], {
    "/api/activity-sessions": new Promise((resolve) => { finish = resolve; })
  });
  const refresh = app.node("refresh").handlers.click();
  await new Promise((resolve) => setImmediate(resolve));
  const labelBeforeActivity = app.node("health-pill").textContent;
  finish({ ok: true, json: async () => ({ data: [] }) });
  await refresh;
  assert.equal(labelBeforeActivity, "Healthy");
});
