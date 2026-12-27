import assert from "node:assert/strict";
import crypto from "node:crypto";
import fs from "node:fs";
import http from "node:http";
import os from "node:os";
import path from "node:path";
import { execFileSync, spawn, spawnSync } from "node:child_process";
import test from "node:test";
import { fileURLToPath } from "node:url";

const REPO_ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const BIN_SCRIPT = path.join(REPO_ROOT, "bin", "scheherazade.js");

const VERSION = JSON.parse(fs.readFileSync(path.join(REPO_ROOT, "package.json"), "utf8")).version;
const TAG = `v${VERSION}`;

test("workspace, npm wrapper and Emacs package target the same CLI release", () => {
  const cargo = fs.readFileSync(path.join(REPO_ROOT, "Cargo.toml"), "utf8");
  const lisp = fs.readFileSync(path.join(REPO_ROOT, "elisp", "scheherazade.el"), "utf8");
  assert.equal(cargo.match(/^\[workspace\.package\]\s+version = "([^"]+)"/m)?.[1], VERSION);
  assert.equal(lisp.match(/^;; Version: (\S+)$/m)?.[1], VERSION);
  assert.equal(lisp.match(/^\(defconst scheherazade-required-version "([^"]+)"/m)?.[1], VERSION);
});

function runBin(args, env, nodeArgs = []) {
  return new Promise((resolve, reject) => {
    const child = spawn(process.execPath, [...nodeArgs, BIN_SCRIPT, ...args], { env });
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

function startMockReleaseServer({ assetName, binaryContent, checksumOverride, manifest, tag = TAG }) {
  let downloadCount = 0;
  const server = http.createServer((req, res) => {
    if (req.url === `/download/${tag}/${assetName}`) {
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
    if (req.url === `/download/${tag}/SHA256SUMS.txt`) {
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
        baseUrl: `http://127.0.0.1:${port}/download/${tag}`,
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

test("the default release URL and cache tag follow package.json", async (t) => {
  const cacheDir = fs.mkdtempSync(path.join(os.tmpdir(), "sch-npx-tag-"));
  t.after(() => fs.rmSync(cacheDir, { recursive: true, force: true }));
  const stub = path.join(cacheDir, "offline.cjs");
  fs.writeFileSync(stub, 'require("node:https").get = url => { throw new Error("offline: " + url); };');
  const result = await runBin(["--version"], {
    ...process.env,
    SCHEHERAZADE_BIN: "",
    SCHEHERAZADE_VERSION: "",
    SCHEHERAZADE_GITHUB_REPO: "",
    SCHEHERAZADE_RELEASE_BASE_URL: "",
    SCHEHERAZADE_CACHE_DIR: cacheDir,
  }, ["--require", stub]);
  assert.equal(result.status, 1);
  const url = `https://github.com/hwiorn/scheherazade/releases/download/${TAG}/${currentAssetName()}`;
  assert.ok(result.stderr.includes(`offline: ${url}`), result.stderr);
  assert.ok(fs.statSync(path.join(cacheDir, TAG)).isDirectory());
});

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
      SCHEHERAZADE_VERSION: "",
    };

    const first = await runBin(["mcp", "--check"], env);
    assert.equal(first.status, 0, `stderr: ${first.stderr}`);
    assert.equal(first.stdout.trim(), "FAKE_SCHEHERAZADE:mcp --check");
    assert.equal(mock.getDownloads(), 1);
    assert.deepEqual(fs.readdirSync(cacheDir), [TAG]);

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
      SCHEHERAZADE_VERSION: "",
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
  ["duplicate", (sha256("#!/bin/sh\necho bad\n") + "  " + currentAssetName() + "\n").repeat(2), /missing SHA-256/i],
  ["malformed", sha256("#!/bin/sh\necho bad\n") + "  " + currentAssetName() + " extra", /missing SHA-256/i],
]) {
  test(`rejects a ${scenario} checksum manifest without installing`, async (t) => {
    const cacheDir = fs.mkdtempSync(path.join(os.tmpdir(), "sch-npx-missing-"));
    t.after(() => fs.rmSync(cacheDir, { recursive: true, force: true }));
    const mock = await startMockReleaseServer({
      assetName: currentAssetName(),
      binaryContent: Buffer.from("#!/bin/sh\necho bad\n"),
      manifest,
      tag: "v0.8.0", // Exercise an explicit version override independent of the package.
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

test("installer registers plain MCP and explains the optional Emacs setup", (t) => {
  const home = fs.mkdtempSync(path.join(os.tmpdir(), "sch-mcp-home-"));
  t.after(() => fs.rmSync(home, { recursive: true, force: true }));
  const installer = path.join(REPO_ROOT, "scripts", "install-mcp.sh");
  const options = {
    env: { ...process.env, HOME: home, SCHEHERAZADE_BIN: process.execPath },
    encoding: "utf8",
  };
  const local = execFileSync("bash", [installer, "all"], options);
  // Cursor installs only the JSON registration, so this path needs no network.
  const piped = execFileSync("bash", ["-s", "--", "cursor"], {
    ...options, input: fs.readFileSync(installer),
  });
  const read = (file) => fs.readFileSync(path.join(home, file), "utf8");
  const json = JSON.parse(read(".claude.json"));
  assert.deepEqual(json.mcpServers.scheherazade.args, ["mcp"]);
  assert.match(read(".codex/config.toml"), /^args = \["mcp"\]$/m);
  for (const help of [local, piped, read(".codex/skills/scheherazade/SKILL.md")]) {
    assert.match(help, /Emacs is off by default/i);
    assert.match(help, /SCHEHERAZADE_TOOL_PROFILE=full/);
    assert.match(help, /mcp --emacs/);
    assert.match(help, /restart/i);
    assert.match(help, /SCHEHERAZADE_NO_EMACS=1/);
  }
});

for (const script of ["install.sh", "install-mcp.sh"]) {
  test(script + " only replaces a binary after unambiguous verification", {
    skip: process.platform === "win32",
  }, (t) => {
    const home = fs.mkdtempSync(path.join(os.tmpdir(), "sch-installer-"));
    t.after(() => fs.rmSync(home, { recursive: true, force: true }));
    const bin = path.join(home, ".local/bin");
    const dest = path.join(bin, "scheherazade");
    const payload = "#!/bin/sh\necho verified\n";
    const entry = sha256(payload).toUpperCase() + "  " + currentAssetName();
    fs.mkdirSync(bin, { recursive: true });
    fs.writeFileSync(dest, "previous", { mode: 0o755 });
    fs.writeFileSync(path.join(home, "curl"), [
      "#!/bin/sh",
      'case "$2" in',
      '  */SHA256SUMS.txt) test "$MANIFEST" != missing || exit 22; printf "%s" "$MANIFEST" > "$4" ;;',
      '  */' + currentAssetName() + ') printf "%s" "$PAYLOAD" > "$4" ;;',
      '  *) exit 3 ;;',
      "esac",
    ].join("\n"), { mode: 0o755 });
    const run = (manifest) => spawnSync("bash", ["-s", "--", script === "install.sh" ? TAG : "cursor"], {
      input: fs.readFileSync(path.join(REPO_ROOT, "scripts", script)),
      env: {
        HOME: home, PATH: home + path.delimiter + process.env.PATH, TMPDIR: home,
        SCHEHERAZADE_BIN: path.join(home, "absent"), MANIFEST: manifest, PAYLOAD: payload,
      },
      encoding: "utf8",
    });
    for (const bad of ["missing", "", entry + ".other", entry + " garbage",
      entry + "\n" + entry, "0".repeat(64) + "  " + currentAssetName()]) {
      const result = run(bad);
      assert.equal(result.status, 1, bad + ": " + result.stderr);
      assert.match(result.stderr, /SHA-256/);
      assert.equal(fs.readFileSync(dest, "utf8"), "previous");
      assert.equal(fs.existsSync(path.join(home, ".cursor/mcp.json")), false);
      assert.deepEqual(fs.readdirSync(bin), ["scheherazade"]);
    }
    const valid = run(entry + "\r\n");
    assert.equal(valid.status, 0, valid.stderr);
    assert.equal(fs.readFileSync(dest, "utf8"), payload);
    fs.accessSync(dest, fs.constants.X_OK);
    assert.deepEqual(fs.readdirSync(bin), ["scheherazade"]);
    if (script === "install-mcp.sh") {
      const config = JSON.parse(fs.readFileSync(path.join(home, ".cursor/mcp.json"), "utf8"));
      assert.equal(config.mcpServers.scheherazade.command, dest);
    }
  });
}
