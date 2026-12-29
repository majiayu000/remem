const assert = require("node:assert/strict");
const vm = require("node:vm");
const { test } = require("node:test");
const { readFileSync } = require("node:fs");
const { join } = require("node:path");

const source = readFileSync(join(__dirname, "../../site/assets/app.js"), "utf8");
for (const lang of ["en", "zh"]) {
  for (const [modern, legacy] of [
    ["ok", "unused"], ["denied", "ok"], ["absent", "ok"],
    ["denied", "false"], ["absent", "false"], ["denied", "throw"],
    ["absent", "throw"], ["absent", "missing"],
  ]) {
    test(`${lang}: clipboard=${modern}; fallback=${legacy}`, async () => {
      const command = { textContent: "example line 1\nexample line 2" };
      const label = { textContent: "" };
      let click, reset, legacyCalls = 0, attached = false;
      let clipboard = "previous value";
      const button = {
        addEventListener(name, fn) { assert.equal(name, "click"); click = fn; },
        querySelector() { return label; },
      };
      const area = {
        style: {}, setAttribute() {}, select() {}, remove() { attached = false; },
      };
      const doc = {
        documentElement: { classList: { add() {} } },
        querySelectorAll() { return []; }, querySelector() { return button; },
        getElementById() { return command; }, createElement() { return area; },
        body: { appendChild() { attached = true; } },
      };
      if (legacy !== "missing") {
        doc.execCommand = (op) => {
          legacyCalls++;
          assert.equal(op, "copy");
          if (legacy === "throw") throw new Error("copy is unavailable");
          if (legacy !== "ok") return false;
          clipboard = area.value;
          return true;
        };
      }
      const navigator = modern === "absent" ? {} : { clipboard: {
        async writeText(text) {
          if (modern === "denied") throw new Error("clipboard is unavailable");
          clipboard = text;
        },
      } };
      vm.runInNewContext(source, {
        document: doc, navigator,
        localStorage: { getItem() { return lang; }, setItem() {} },
        window: { setTimeout(fn) { reset = fn; } },
        IntersectionObserver: class {},
      });
      await click({ currentTarget: button });
      const ok = modern === "ok" || legacy === "ok";
      assert.equal(label.textContent, ok ? (lang === "en" ? "Copied" : "已复制")
        : (lang === "en" ? "Select and copy manually" : "请选中命令并手动复制"));
      assert.equal(clipboard, ok ? command.textContent : "previous value");
      assert.equal(legacyCalls, modern === "ok" || legacy === "missing" ? 0 : 1);
      assert.equal(attached, false);
      reset();
      assert.equal(label.textContent, lang === "en" ? "Copy" : "复制");
    });
  }
}
