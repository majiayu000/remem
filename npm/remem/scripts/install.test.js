"use strict";

const assert = require("node:assert/strict");
const test = require("node:test");

const packageJson = require("../package.json");
const {
  BASE_URL,
  VERSION,
  codesignBinary,
  resolveAsset,
  shouldCodesign,
  smokeBinary,
} = require("./install");

test("installer version follows package.json", () => {
  assert.equal(VERSION, packageJson.version);
  assert.equal(
    BASE_URL,
    `https://github.com/majiayu000/remem/releases/download/v${packageJson.version}`
  );
});

test("resolveAsset reads checksummed release manifest asset", () => {
  const manifest = {
    versions: {
      [VERSION]: {
        base_url: "https://example.test/remem/releases/download/custom",
        assets: {
          "linux-x64": {
            file: "remem-linux-x64.tar.gz",
            sha256: "a".repeat(64),
          },
        },
      },
    },
  };

  assert.deepEqual(resolveAsset(manifest, VERSION, "linux-x64"), {
    file: "remem-linux-x64.tar.gz",
    sha256: "a".repeat(64),
    url: "https://example.test/remem/releases/download/custom/remem-linux-x64.tar.gz",
  });
});

test("resolveAsset accepts only platform release archive basenames", () => {
  for (const key of ["darwin-arm64", "darwin-x64", "linux-arm64", "linux-x64"]) {
    const manifest = {
      versions: {
        [VERSION]: {
          assets: {
            [key]: {
              file: `remem-${key}.tar.gz`,
              sha256: "a".repeat(64),
            },
          },
        },
      },
    };

    assert.equal(resolveAsset(manifest, VERSION, key).file, `remem-${key}.tar.gz`);
  }
});

test("resolveAsset rejects unsafe manifest file names", () => {
  for (const file of [
    "../remem-linux-x64.tar.gz",
    "/tmp/remem-linux-x64.tar.gz",
    "nested/remem-linux-x64.tar.gz",
    "https://example.test/remem-linux-x64.tar.gz",
    "remem-darwin-x64.tar.gz",
  ]) {
    const manifest = {
      versions: {
        [VERSION]: {
          assets: {
            "linux-x64": {
              file,
              sha256: "a".repeat(64),
            },
          },
        },
      },
    };

    assert.throws(() => resolveAsset(manifest, VERSION, "linux-x64"), /unsafe file name/);
  }
});

test("resolveAsset rejects missing checksums", () => {
  const manifest = {
    versions: {
      [VERSION]: {
        assets: {
          "linux-x64": {
            file: "remem-linux-x64.tar.gz",
            sha256: "not-a-sha",
          },
        },
      },
    },
  };

  assert.throws(
    () => resolveAsset(manifest, VERSION, "linux-x64"),
    /missing a valid sha256/
  );
});

test("codesign is required only for darwin arm64", () => {
  assert.equal(shouldCodesign("darwin", "arm64"), true);
  assert.equal(shouldCodesign("darwin", "x64"), false);
  assert.equal(shouldCodesign("linux", "arm64"), false);
  assert.equal(shouldCodesign("linux", "x64"), false);
});

test("codesignBinary skips non-darwin-arm64 platforms", () => {
  let called = false;
  assert.equal(
    codesignBinary("/tmp/remem", {
      platform: "linux",
      arch: "x64",
      spawnSync: () => {
        called = true;
        return { status: 0 };
      },
    }),
    false
  );
  assert.equal(called, false);
});

test("codesignBinary invokes ad-hoc signing on darwin arm64", () => {
  const calls = [];
  assert.equal(
    codesignBinary("/tmp/remem", {
      platform: "darwin",
      arch: "arm64",
      spawnSync: (cmd, args, options) => {
        calls.push({ cmd, args, options });
        return { status: 0, stdout: "", stderr: "" };
      },
    }),
    true
  );
  assert.deepEqual(calls[0].cmd, "codesign");
  assert.deepEqual(calls[0].args, ["--force", "--sign", "-", "/tmp/remem"]);
});

test("codesignBinary fails closed on darwin arm64 signing failure", () => {
  assert.throws(
    () =>
      codesignBinary("/tmp/remem", {
        platform: "darwin",
        arch: "arm64",
        spawnSync: () => ({ status: 1, stdout: "", stderr: "rejected" }),
      }),
    /codesign failed.*rejected/
  );
});

test("smokeBinary runs remem --version", () => {
  const output = smokeBinary("/tmp/remem", {
    spawnSync: (cmd, args) => {
      assert.equal(cmd, "/tmp/remem");
      assert.deepEqual(args, ["--version"]);
      return { status: 0, stdout: `remem ${VERSION} (schema v34)\n`, stderr: "" };
    },
  });
  assert.equal(output, `remem ${VERSION} (schema v34)`);
});

test("smokeBinary requires the release version before replacing the CLI", () => {
  for (const stdout of [
    `remem ${VERSION}-other (schema v34)\n`,
    `remem ${VERSION}0 (schema v34)\n`,
    `other ${VERSION} (schema v34)\n`,
    "",
  ]) {
    assert.throws(
      () => smokeBinary("/tmp/remem", {
        spawnSync: () => ({ status: 0, stdout, stderr: "" }),
      }),
      /binary version mismatch/
    );
  }
});

// Exercise the installed npm entry points in a disposable package, without a release download.
test("a failed npm rebuild leaves the previous CLI usable", { skip: process.platform === "win32" }, (t) => {
  const fs = require("node:fs");
  const os = require("node:os");
  const path = require("node:path");
  const { spawnSync } = require("node:child_process");
  const { platformKey } = require("./platform");
  const pkg = fs.mkdtempSync(path.join(os.tmpdir(), "remem-rebuild-test-"));
  t.after(() => fs.rmSync(pkg, { recursive: true, force: true }));
  const source = path.join(__dirname, "..");
  for (const name of ["package.json", "bin", "scripts"]) {
    fs.cpSync(path.join(source, name), path.join(pkg, name), { recursive: true });
  }
  const vendor = path.join(pkg, "vendor", platformKey());
  fs.mkdirSync(vendor, { recursive: true });
  fs.writeFileSync(path.join(vendor, "remem"), "#!/bin/sh\necho previous-runtime\n", { mode: 0o755 });
  const offline = path.join(pkg, "offline.cjs");
  fs.writeFileSync(offline, 'require("node:https").get = () => { throw new Error("fixture offline"); };');
  const run = (...args) => spawnSync(process.execPath, args, {
    cwd: pkg,
    encoding: "utf8",
    env: { HOME: pkg, PATH: process.env.PATH },
  });
  const rebuild = run("--require", offline, "scripts/install.js");
  assert.equal(rebuild.status, 1);
  assert.match(rebuild.stderr, /fixture offline/);
  const cli = run("bin/remem.js", "--version");
  assert.equal(cli.status, 0, cli.stderr);
  assert.equal(cli.stdout.trim(), "previous-runtime");
  assert.deepEqual(fs.readdirSync(vendor), ["remem"]);
});

for (const interrupted of ["manifest", "archive"]) {
  test(`postinstall fails cleanly when the ${interrupted} response ends early`, { skip: process.platform === "win32" }, async (t) => {
    const fs = require("node:fs");
    const http = require("node:http");
    const os = require("node:os");
    const path = require("node:path");
    const { execFile } = require("node:child_process");
    const { once } = require("node:events");
    const { platformKey } = require("./platform");
    const key = platformKey();
    const pkg = fs.mkdtempSync(path.join(os.tmpdir(), "remem-interrupted-install-"));
    t.after(() => fs.rmSync(pkg, { recursive: true, force: true }));
    for (const name of ["package.json", "scripts"]) {
      fs.cpSync(path.join(__dirname, "..", name), path.join(pkg, name), { recursive: true });
    }

    const manifest = JSON.stringify({ versions: { [VERSION]: { assets: {
      [key]: { file: `remem-${key}.tar.gz`, sha256: "a".repeat(64) },
    } } } });
    const server = http.createServer((req, res) => {
      const stage = req.url.endsWith(".json") ? "manifest" : "archive";
      const body = stage === "manifest" ? manifest : "partial archive";
      // Simulate an otherwise successful transfer that closes before Content-Length.
      const length = Buffer.byteLength(body) + (stage === interrupted ? 20 : 0);
      res.writeHead(200, { "content-length": length, connection: "close" });
      res.end(body);
    });
    server.listen(0, "127.0.0.1");
    await once(server, "listening");
    t.after(() => server.close());
    const fixture = path.join(pkg, "loopback.cjs");
    fs.writeFileSync(fixture, `
      require("node:https").get = (url, cb) =>
        require("node:http").get("http://127.0.0.1:${server.address().port}" + new URL(url).pathname, cb);
    `);
    const result = await new Promise((resolve) => {
      execFile(process.execPath, ["--require", fixture, "scripts/install.js"], {
        cwd: pkg, encoding: "utf8", timeout: 10000,
        env: { HOME: pkg, REMEM_DATA_DIR: path.join(pkg, "data"), PATH: process.env.PATH },
      }, (error, _stdout, stderr) => resolve({ code: error ? error.code : 0, stderr }));
    });
    assert.equal(result.code, 1, result.stderr);
    assert.match(result.stderr, /aborted|premature close|reset/i);
    assert.deepEqual(fs.readdirSync(path.join(pkg, "vendor", key)), []);
  });
}
