import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import test from "node:test";
import { fileURLToPath } from "node:url";
import zlib from "node:zlib";

import { assertJsonFrameLines, startAddon } from "./helpers/mock-metro.js";
import { listTarEntries, readTarEntry } from "./helpers/tar.js";

const sdkRoot = fileURLToPath(new URL("..", import.meta.url));
function runNpm(command, cwd, timeout) {
  // A single command string avoids Node's args-with-shell deprecation warning.
  return spawnSync(command, {
    cwd,
    encoding: "utf8",
    shell: true,
    timeout,
  });
}

const run = {
  type: "request",
  id: "m-1",
  method: "addon.run",
  params: { api: 1, protocol: "timetable/0.1", args: [] },
};
const shutdown = { type: "notification", method: "addon.shutdown", params: {} };

test("npm pack output installs into a temporary project and the example runs", { timeout: 180000 }, async (t) => {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), "metro-sdk-pack-"));
  t.after(() => {
    fs.rmSync(root, { recursive: true, force: true });
  });

  const packDir = path.join(root, "pack");
  const projectDir = path.join(root, "project");
  fs.mkdirSync(packDir, { recursive: true });
  fs.mkdirSync(projectDir, { recursive: true });

  const pack = runNpm(
    `npm pack --silent --pack-destination "${packDir}"`,
    sdkRoot,
    120000,
  );
  assert.equal(
    pack.status,
    0,
    `npm pack failed\nstdout:\n${pack.stdout}\nstderr:\n${pack.stderr}`,
  );

  const tarballs = fs.readdirSync(packDir).filter((name) => name.endsWith(".tgz"));
  assert.equal(tarballs.length, 1, `expected one tarball, got ${tarballs.join(", ")}`);
  const tarball = path.join(packDir, tarballs[0]);

  const tar = zlib.gunzipSync(fs.readFileSync(tarball));
  const entries = listTarEntries(tar);
  const names = entries.map((entry) => entry.name);

  assert.ok(names.includes("package/package.json"), "tarball must contain package.json");
  assert.ok(names.includes("package/dist/index.js"), "tarball must contain dist/index.js");
  assert.ok(names.includes("package/dist/index.d.ts"), "tarball must contain dist/index.d.ts");
  assert.ok(names.includes("package/README.md"), "tarball must contain README.md");
  assert.ok(
    names.includes("package/examples/hello-addon.js"),
    "tarball must contain the example addon",
  );
  assert.ok(!names.some((name) => name.startsWith("package/src/")), "tarball must not contain src/");
  assert.ok(!names.some((name) => name.startsWith("package/test/")), "tarball must not contain test/");
  assert.ok(
    !names.some((name) => name.startsWith("package/node_modules/")),
    "tarball must not contain node_modules/",
  );
  assert.deepEqual(
    names.filter((name) => name.endsWith(".ts") && !name.endsWith(".d.ts")),
    [],
    "tarball must not contain TypeScript sources",
  );

  const packaged = JSON.parse(readTarEntry(tar, "package/package.json").toString("utf8"));
  const source = JSON.parse(fs.readFileSync(path.join(sdkRoot, "package.json"), "utf8"));
  assert.equal(packaged.name, "@neko-makura/metro-addon-sdk");
  assert.equal(packaged.version, source.version);
  assert.equal(packaged.type, "module");
  assert.equal(packaged.engines.node, ">=22 <27");
  assert.equal(packaged.dependencies, undefined);
  assert.equal(packaged.scripts?.postinstall, undefined);

  fs.writeFileSync(
    path.join(projectDir, "package.json"),
    JSON.stringify({ name: "metro-sdk-smoke", private: true, type: "module" }, null, 2),
  );

  const install = runNpm(
    `npm install --ignore-scripts --no-audit --no-fund --no-package-lock "${tarball}"`,
    projectDir,
    120000,
  );
  assert.equal(
    install.status,
    0,
    `npm install failed\nstdout:\n${install.stdout}\nstderr:\n${install.stderr}`,
  );

  const installedExample = path.join(
    projectDir,
    "node_modules",
    "@neko-makura",
    "metro-addon-sdk",
    "examples",
    "hello-addon.js",
  );
  assert.ok(fs.existsSync(installedExample), "installed package must contain the example");

  const metro = startAddon(installedExample, { cwd: projectDir });
  t.after(() => {
    if (metro.child.exitCode === null) metro.child.kill("SIGKILL");
  });
  metro.send(run);

  const started = await metro.nextFrame();
  assert.equal(started.params.phase, "started");

  let request;
  for (;;) {
    const frame = await metro.nextFrame();
    if (frame.type === "request") {
      request = frame;
      break;
    }
  }
  assert.equal(request.method, "repo.head");
  metro.send({ type: "response", id: request.id, result: { head: null, line: "central" } });

  let response;
  for (;;) {
    const frame = await metro.nextFrame();
    if (frame.type === "response") {
      response = frame;
      break;
    }
  }
  assert.equal(response.id, "m-1");
  assert.deepEqual(response.result, { ok: true });

  metro.send(shutdown);
  const exit = await metro.waitExit();
  assert.equal(exit.code, 0);

  assertJsonFrameLines(metro.rawStdout());
  assert.doesNotMatch(metro.rawStdout(), /hello-addon/);
  assert.match(metro.stderr(), /hello-addon: args/);
});
