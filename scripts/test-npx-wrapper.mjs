import assert from "node:assert/strict";
import crypto from "node:crypto";
import fs from "node:fs";
import http from "node:http";
import os from "node:os";
import path from "node:path";
import { spawn } from "node:child_process";
import test from "node:test";
import { fileURLToPath } from "node:url";

const REPO_ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const BIN_SCRIPT = path.join(REPO_ROOT, "bin", "scheherazade.js");

function runBin(args, env) {
  return new Promise((resolve, reject) => {
    const child = spawn(process.execPath, [BIN_SCRIPT, ...args], { env });
    let stdout = "";
    let stderr = "";
    child.stdout.on("data", (d) => (stdout += d.toString("utf8")));
    child.stderr.on("data", (d) => (stderr += d.toString("utf8")));
    child.on("error", reject);
    child.on("close", (status) => resolve({ status, stdout, stderr }));
  });
}

function sha256(buf) {
  return crypto.createHash("sha256").update(buf).digest("hex");
}

function startMockReleaseServer({ assetName, binaryContent, checksumOverride, manifest }) {
  let downloadCount = 0;
  const server = http.createServer((req, res) => {
    if (req.url === `/download/v0.8.0/${assetName}`) {
      res.writeHead(302, { Location: `/cdn/${assetName}` });
      res.end();
      return;
    }
    if (req.url === `/cdn/${assetName}`) {
      downloadCount += 1;
      res.writeHead(200, { "Content-Type": "application/octet-stream" });
      res.end(binaryContent);
      return;
    }
    if (req.url === "/download/v0.8.0/SHA256SUMS.txt") {
      if (manifest !== undefined) {
        res.writeHead(manifest === null ? 404 : 200);
        res.end(manifest ?? "not found");
        return;
      }
      const hash = checksumOverride ?? sha256(binaryContent);
      res.writeHead(200, { "Content-Type": "text/plain" });
      res.end(`${hash}  ${assetName}\n`);
      return;
    }
    res.writeHead(404);
    res.end("not found");
  });

  return new Promise((resolve) => {
    server.listen(0, "127.0.0.1", () => {
      const { port } = server.address();
      resolve({
        baseUrl: `http://127.0.0.1:${port}/download/v0.8.0`,
        getDownloads: () => downloadCount,
        close: () =>
          new Promise((r) => {
            server.closeAllConnections?.();
            server.close(r);
          }),
      });
    });
  });
}

function currentAssetName() {
  const key = `${process.platform}:${process.arch}`;
  const map = {
    "linux:x64": "scheherazade-x86_64-unknown-linux-gnu",
    "linux:arm64": "scheherazade-aarch64-unknown-linux-gnu",
    "darwin:x64": "scheherazade-x86_64-apple-darwin",
    "darwin:arm64": "scheherazade-aarch64-apple-darwin",
    "win32:x64": "scheherazade-x86_64-pc-windows-msvc.exe",
    "win32:arm64": "scheherazade-aarch64-pc-windows-msvc.exe",
  };
  return map[key];
}

test("downloads binary via redirect, verifies SHA-256, keeps stdout clean, and reuses cache", async () => {
  const assetName = currentAssetName();
  assert.ok(assetName, "supported host platform");

  const fakeBinary = Buffer.from("#!/bin/sh\necho \"FAKE_SCHEHERAZADE:$*\"\n", "utf8");
  const mock = await startMockReleaseServer({ assetName, binaryContent: fakeBinary });
  const cacheDir = fs.mkdtempSync(path.join(os.tmpdir(), "sch-npx-test-"));

  try {
    const env = {
      ...process.env,
      SCHEHERAZADE_RELEASE_BASE_URL: mock.baseUrl,
      SCHEHERAZADE_CACHE_DIR: cacheDir,
      SCHEHERAZADE_BIN: "",
    };

    const first = await runBin(["mcp", "--check"], env);
    assert.equal(first.status, 0, `stderr: ${first.stderr}`);
    assert.equal(first.stdout.trim(), "FAKE_SCHEHERAZADE:mcp --check");
    assert.equal(mock.getDownloads(), 1);

    const second = await runBin(["--version"], env);
    assert.equal(second.status, 0, `stderr: ${second.stderr}`);
    assert.equal(second.stdout.trim(), "FAKE_SCHEHERAZADE:--version");
    assert.equal(mock.getDownloads(), 1, "must reuse cached binary without re-downloading");
  } finally {
    await mock.close();
    fs.rmSync(cacheDir, { recursive: true, force: true });
  }
});

test("rejects binary when SHA-256 checksum mismatches", async () => {
  const assetName = currentAssetName();
  const fakeBinary = Buffer.from("#!/bin/sh\necho bad\n", "utf8");
  const mock = await startMockReleaseServer({
    assetName,
    binaryContent: fakeBinary,
    checksumOverride: "0".repeat(64),
  });
  const cacheDir = fs.mkdtempSync(path.join(os.tmpdir(), "sch-npx-bad-"));

  try {
    const env = {
      ...process.env,
      SCHEHERAZADE_RELEASE_BASE_URL: mock.baseUrl,
      SCHEHERAZADE_CACHE_DIR: cacheDir,
      SCHEHERAZADE_BIN: "",
    };

    const res = await runBin(["--version"], env);
    assert.notEqual(res.status, 0);
    assert.match(res.stderr, /SHA-256 mismatch/i);
    assert.equal(res.stdout, "", "must not write error logs to stdout");
  } finally {
    await mock.close();
    fs.rmSync(cacheDir, { recursive: true, force: true });
  }
});

for (const [scenario, manifest, error] of [
  ["missing", null, /HTTP 404/],
  ["empty", "", /missing SHA-256/i],
  ["unrelated", "0".repeat(64) + "  other", /missing SHA-256/i],
]) {
  test(`rejects a ${scenario} checksum manifest without installing`, async (t) => {
    const cacheDir = fs.mkdtempSync(path.join(os.tmpdir(), "sch-npx-missing-"));
    t.after(() => fs.rmSync(cacheDir, { recursive: true, force: true }));
    const mock = await startMockReleaseServer({
      assetName: currentAssetName(),
      binaryContent: Buffer.from("#!/bin/sh\necho bad\n"),
      manifest,
    });
    t.after(mock.close);
    const res = await runBin(["--version"], {
      ...process.env,
      SCHEHERAZADE_RELEASE_BASE_URL: mock.baseUrl,
      SCHEHERAZADE_CACHE_DIR: cacheDir,
      SCHEHERAZADE_BIN: "",
      SCHEHERAZADE_VERSION: "0.8.0",
    });
    assert.equal(res.status, 1);
    assert.match(res.stderr, error);
    assert.equal(res.stdout, "");
    assert.deepEqual(fs.readdirSync(path.join(cacheDir, "v0.8.0")), []);
  });
}
