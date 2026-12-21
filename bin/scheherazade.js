#!/usr/bin/env node
"use strict";

const crypto = require("node:crypto");
const fs = require("node:fs");
const http = require("node:http");
const https = require("node:https");
const os = require("node:os");
const path = require("node:path");
const { spawn } = require("node:child_process");

const PKG = require("../package.json");
const MAX_REDIRECTS = 10;

const TARGET_MAP = {
  "darwin:arm64": "aarch64-apple-darwin",
  "darwin:x64": "x86_64-apple-darwin",
  "linux:arm64": "aarch64-unknown-linux-gnu",
  "linux:x64": "x86_64-unknown-linux-gnu",
  "win32:arm64": "aarch64-pc-windows-msvc.exe",
  "win32:x64": "x86_64-pc-windows-msvc.exe",
};

function resolveAssetName() {
  const key = `${process.platform}:${process.arch}`;
  const target = TARGET_MAP[key];
  if (!target) {
    throw new Error(
      `Unsupported platform for prebuilt scheherazade binary: ${key}. Build from source with: cargo install --path crates/sch-cli`
    );
  }
  return `scheherazade-${target}`;
}

function resolveCacheRoot() {
  if (process.env.SCHEHERAZADE_CACHE_DIR) {
    return process.env.SCHEHERAZADE_CACHE_DIR;
  }
  if (process.platform === "win32") {
    const base = process.env.LOCALAPPDATA || path.join(os.homedir(), "AppData", "Local");
    return path.join(base, "scheherazade", "bin");
  }
  const base = process.env.XDG_CACHE_HOME || path.join(os.homedir(), ".cache");
  return path.join(base, "scheherazade", "bin");
}

function resolveTag() {
  const override = (process.env.SCHEHERAZADE_VERSION || "").trim();
  if (override) {
    return override === "latest" || override.startsWith("v") ? override : `v${override}`;
  }
  return `v${PKG.version}`;
}

function resolveBaseUrl(tag) {
  if (process.env.SCHEHERAZADE_RELEASE_BASE_URL) {
    return process.env.SCHEHERAZADE_RELEASE_BASE_URL.replace(/\/+$/, "");
  }
  const repo = process.env.SCHEHERAZADE_GITHUB_REPO || "hwiorn/scheherazade";
  if (tag === "latest") {
    return `https://github.com/${repo}/releases/latest/download`;
  }
  return `https://github.com/${repo}/releases/download/${tag}`;
}

function fetchBuffer(urlStr, redirectsLeft = MAX_REDIRECTS) {
  return new Promise((resolve, reject) => {
    const parsed = new URL(urlStr);
    const client = parsed.protocol === "http:" ? http : https;
    const req = client.get(
      parsed,
      {
        headers: {
          "User-Agent": `scheherazade-npx/${PKG.version}`,
          Accept: "application/octet-stream, text/plain, */*",
        },
      },
      (res) => {
        const status = res.statusCode || 0;
        if ([301, 302, 303, 307, 308].includes(status) && res.headers.location) {
          res.resume();
          if (redirectsLeft <= 0) {
            reject(new Error(`Too many redirects fetching ${urlStr}`));
            return;
          }
          const nextUrl = new URL(res.headers.location, parsed).toString();
          resolve(fetchBuffer(nextUrl, redirectsLeft - 1));
          return;
        }
        if (status !== 200) {
          res.resume();
          const err = new Error(`HTTP ${status} fetching ${urlStr}`);
          err.statusCode = status;
          reject(err);
          return;
        }
        const chunks = [];
        res.on("data", (chunk) => chunks.push(chunk));
        res.on("end", () => resolve(Buffer.concat(chunks)));
        res.on("error", reject);
      }
    );
    req.on("error", reject);
  });
}

function parseExpectedSha256(sumsText, assetName) {
  for (const line of sumsText.split(/\r?\n/)) {
    const trimmed = line.trim();
    if (!trimmed) continue;
    const parts = trimmed.split(/\s+/);
    if (parts.length >= 2 && parts[1].replace(/^\*/, "") === assetName) {
      return parts[0].toLowerCase();
    }
  }
  return null;
}

function isExecutable(filePath) {
  try {
    fs.accessSync(filePath, process.platform === "win32" ? fs.constants.F_OK : fs.constants.X_OK);
    return true;
  } catch {
    return false;
  }
}

async function ensureBinary() {
  const explicitBin = (process.env.SCHEHERAZADE_BIN || "").trim();
  if (explicitBin) {
    return explicitBin;
  }

  const assetName = resolveAssetName();
  const tag = resolveTag();
  const binName = process.platform === "win32" ? "scheherazade.exe" : "scheherazade";
  const destDir = path.join(resolveCacheRoot(), tag);
  const destPath = path.join(destDir, binName);

  if (isExecutable(destPath)) {
    return destPath;
  }

  fs.mkdirSync(destDir, { recursive: true });
  const baseUrl = resolveBaseUrl(tag);
  const binUrl = `${baseUrl}/${assetName}`;
  const sumsUrl = `${baseUrl}/SHA256SUMS.txt`;

  process.stderr.write(`[scheherazade] downloading ${binUrl}...\n`);
  const binData = await fetchBuffer(binUrl);

  let sumsText = null;
  try {
    const sumsBuf = await fetchBuffer(sumsUrl);
    sumsText = sumsBuf.toString("utf8");
  } catch (err) {
    if (err && err.statusCode !== 404) {
      throw err;
    }
  }

  if (sumsText) {
    const expected = parseExpectedSha256(sumsText, assetName);
    if (expected) {
      const actual = crypto.createHash("sha256").update(binData).digest("hex").toLowerCase();
      if (actual !== expected) {
        throw new Error(
          `SHA-256 mismatch for ${assetName} (expected ${expected}, got ${actual})`
        );
      }
    }
  }

  const tmpPath = path.join(
    destDir,
    `.${binName}.${process.pid}.${crypto.randomBytes(4).toString("hex")}.tmp`
  );
  try {
    fs.writeFileSync(tmpPath, binData, { mode: 0o755 });
    if (process.platform !== "win32") {
      fs.chmodSync(tmpPath, 0o755);
    }
    fs.renameSync(tmpPath, destPath);
  } catch (err) {
    try {
      fs.unlinkSync(tmpPath);
    } catch {
      // ignore cleanup error
    }
    if (isExecutable(destPath)) {
      return destPath;
    }
    throw err;
  }

  process.stderr.write(`[scheherazade] installed -> ${destPath}\n`);
  return destPath;
}

async function main() {
  const binPath = await ensureBinary();
  const child = spawn(binPath, process.argv.slice(2), {
    stdio: "inherit",
    windowsHide: false,
  });

  const forwardSignal = (sig) => {
    if (!child.killed) {
      try {
        child.kill(sig);
      } catch {
        // ignore if child already exited
      }
    }
  };
  process.on("SIGINT", () => forwardSignal("SIGINT"));
  process.on("SIGTERM", () => forwardSignal("SIGTERM"));

  child.on("error", (err) => {
    process.stderr.write(`[scheherazade] failed to launch ${binPath}: ${err.message}\n`);
    process.exit(1);
  });

  child.on("exit", (code, signal) => {
    if (signal) {
      process.kill(process.pid, signal);
      return;
    }
    process.exit(code ?? 1);
  });
}

main().catch((err) => {
  process.stderr.write(`[scheherazade] error: ${err.message}\n`);
  process.exit(1);
});
