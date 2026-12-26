"use strict";

const assert = require("node:assert/strict");
const test = require("node:test");
const { runProcess } = require("./server");

test("process bridge preserves UTF-8 split across stdout and stderr chunks", async () => {
  const script = `
    const out = Buffer.from('{"title":"记忆🧠"}');
    const err = Buffer.from('诊断🧠');
    const splitOut = out.indexOf(Buffer.from('记')) + 1;
    const splitErr = err.indexOf(Buffer.from('🧠')) + 2;
    process.stdout.write(out.subarray(0, splitOut));
    process.stderr.write(err.subarray(0, splitErr));
    setTimeout(() => {
      process.stdout.end(out.subarray(splitOut));
      process.stderr.end(err.subarray(splitErr));
      process.exitCode = 7;
    }, 50);
  `;
  const result = await runProcess(process.execPath, ["-e", script]);
  assert.equal(result.status, 7);
  assert.equal(result.signal, null);
  assert.deepEqual(JSON.parse(result.stdout), { title: "记忆🧠" });
  assert.equal(result.stderr, "诊断🧠");
});

test("process bridge drains inherited output pipes before returning", async () => {
  // The producer exits first; its helper still owns the write ends of the pipes.
  const helper = "setTimeout(() => { process.stdout.end('tail'); process.stderr.end('detail'); }, 60)";
  const producer = `
    const helper = require('node:child_process').spawn(process.execPath, ['-e', ${JSON.stringify(helper)}],
      { stdio: ['ignore', 'inherit', 'inherit'] });
    helper.unref();
  `;
  const result = await runProcess(process.execPath, ["-e", producer]);
  assert.equal(result.status, 0);
  assert.equal(result.stdout, "tail");
  assert.equal(result.stderr, "detail");
});

test("process bridge keeps its deadline while waiting for a pipe to close", async () => {
  const producer = `
    const helper = require('node:child_process').spawn(process.execPath, ['-e', 'setTimeout(() => {}, 1200)'],
      { stdio: ['ignore', 'inherit', 'inherit'] });
    helper.unref();
  `;
  await assert.rejects(runProcess(process.execPath, ["-e", producer], { timeoutMs: 300 }),
    /timed out after 300ms/);
});
