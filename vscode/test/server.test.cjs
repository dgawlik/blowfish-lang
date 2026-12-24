/**
 * @file End-to-end integration test suite for the bundled Blowfish LSP server.
 *
 * Launches `dist/server.js --stdio` over JSON-RPC using Node's built-in
 * `node:test` runner against an isolated temporary workspace containing a
 * synthetic multi-bundle project (path, `.bfz` archive, dev, missing, and
 * local registry dependencies).
 *
 * Exercises standard LSP lifecycle and language features (incremental sync,
 * completion, hover, go-to-definition, diagnostics, configuration/trust
 * updates, and watched-file invalidation), the custom `blowfish/source`
 * request for virtual archived sources, UTF-16 position accuracy, and
 * edit-to-completion latency against the repository's 1BRC benchmark sample.
 */

const { test, before, after } = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs"),
  path = require("node:path"),
  os = require("node:os");
const { spawn } = require("node:child_process");
const rpc = require("vscode-jsonrpc/node");
const { URI } = require("vscode-uri");
const { zipSync, strToU8 } = require("fflate");

// Include a space in the temp directory name to exercise URI encoding and path handling.
/** Root directory for all temporary test fixtures created during this run. */
const root = fs.mkdtempSync(path.join(os.tmpdir(), "blowfish editor "));

/**
 * Resolves a fixture path relative to {@link root} into a `file://` URI string.
 *
 * @param {string} name - POSIX-style path relative to the temporary workspace root.
 * @returns {string} Encoded LSP document URI.
 */
const uri = (name) => URI.file(path.join(root, name)).toString();

/**
 * Writes a fixture file under {@link root}, creating parent directories as needed.
 *
 * Strings and `Uint8Array` buffers are written verbatim; all other values are
 * JSON-serialized.
 *
 * @param {string} name - Path relative to {@link root}.
 * @param {string | Uint8Array | unknown} text - Raw text, binary archive bytes, or JSON value.
 */
const write = (name, text) => {
  const p = path.join(root, name);
  fs.mkdirSync(path.dirname(p), { recursive: true });
  fs.writeFileSync(
    p,
    typeof text === "string" || text instanceof Uint8Array
      ? text
      : JSON.stringify(text),
  );
};

/** Default scratch source file used by tests that do not specify a custom path. */
const src = "project/src/main.bf";

/** Spawned LSP server child process, JSON-RPC connection, and shared global document version. */
let server,
  connection,
  version = 0;

/** Tracks fixture paths that have already been opened via `textDocument/didOpen`. */
const open = new Set();

/** Chronological log of all `textDocument/publishDiagnostics` notifications received. */
const reports = [];

/**
 * Waits for a `publishDiagnostics` notification matching a document URI and version.
 *
 * Polls {@link reports} starting at `from` every 15 ms (up to 3 seconds) so callers
 * can ignore stale diagnostics emitted before a test action.
 *
 * @param {string} name - Fixture path relative to {@link root}.
 * @param {number} [from=0] - Index in {@link reports} at which to begin scanning.
 * @param {number} [expected=version] - Expected LSP document version number.
 * @returns {Promise<Array<object>>} Diagnostics array reported for the target version.
 */
async function report(name, from = 0, expected = version) {
  for (let i = 0; i < 200; i++) {
    const found = reports
      .slice(from)
      .find((r) => r.uri === uri(name) && r.version === expected);
    if (found) return found.diagnostics;
    await new Promise((resolve) => setTimeout(resolve, 15));
  }
  assert.fail("Missing diagnostics for " + name + " version " + expected);
}

// Provision the shared multi-bundle workspace fixture, spawn `dist/server.js`,
// attach the stdio JSON-RPC connection, and initialize in trusted mode.
before(async () => {
  write("project/bundle.json", {
    name: "example/demo",
    kind: "app",
    main: "src/main.bf",
    dependencies: {
      "demo/my-lib": { alias: "lib", source: { path: "../dep" } },
      "demo/common": { source: { zip: "../common.bfz" } },
      "demo/missing": { source: { registry: "default", version: "1" } },
    },
    test: {
      dev_dependencies: { "demo/helpers": { source: { path: "../helpers" } } },
    },
  });
  write("helpers/bundle.json", { name: "demo/helpers" });
  write("helpers/src/lib.bf", "pub fn helper() {}");
  write("dep/bundle.json", { name: "demo/my-lib", root: "src/api.bf" });
  write(
    "dep/src/api.bf",
    "//! Useful geometry.\npub use model::{Point, create as make, Show, Distance, hide, Secret}",
  );
  write(
    "dep/src/model.bf",
    [
      "/// Distance in metres.",
      "pub alias Distance = Int",
      "pub type Point = {",
      "  /// Horizontal position.",
      "  x: Distance,",
      "  name: Str,",
      "}",
      "// Make a point.",
      "// Origin is zero.",
      'pub fn create() -> Point { Point { x: 0, name: "p" } }',
      "pub interface Show {",
      " /// Display position.",
      " fn show(self) -> Str",
      "}",
      "impl Show for Point { fn show(self) -> Str { self.name } }",
      "pub opaque type Secret = { hidden: Int }",
      "pub fn hide() -> Secret {}",
      "fn hidden() {}",
    ].join("\n"),
  );
  write(
    "common.bfz",
    zipSync({
      "bundle.json": strToU8('{"name":"demo/common"}'),
      "src/lib.bf": strToU8("/// Archived.\npub fn archived() -> Int { 4 }"),
    }),
  );
  server = spawn(process.execPath, ["dist/server.js", "--stdio"], {
    stdio: ["pipe", "pipe", "inherit"],
  });
  connection = rpc.createMessageConnection(
    new rpc.StreamMessageReader(server.stdout),
    new rpc.StreamMessageWriter(server.stdin),
  );
  connection.onNotification("textDocument/publishDiagnostics", (params) =>
    reports.push(params),
  );
  connection.listen();
  await connection.sendRequest("initialize", {
    processId: process.pid,
    capabilities: {},
    initializationOptions: { trusted: true },
  });
  await connection.sendNotification("initialized", {});
});

// Perform graceful LSP shutdown, tear down IPC/process resources, and delete temp fixtures.
after(async () => {
  await connection.sendRequest("shutdown");
  await connection.sendNotification("exit");
  connection.dispose();
  server.kill();
  fs.rmSync(root, { recursive: true, force: true });
});

/**
 * Publishes new full text for a document, sending `didOpen` on first use and
 * `didChange` on subsequent updates with a monotonically increasing version.
 *
 * @param {string} text - Complete document contents to synchronize.
 * @param {string} [name=src] - Fixture path relative to {@link root}.
 * @returns {Promise<void>}
 */
async function update(text, name = src) {
  const doc = { uri: uri(name), version: ++version };
  if (open.has(name))
    await connection.sendNotification("textDocument/didChange", {
      textDocument: doc,
      contentChanges: [{ text }],
    });
  else {
    open.add(name);
    await connection.sendNotification("textDocument/didOpen", {
      textDocument: { ...doc, languageId: "blowfish", text },
    });
  }
}

/**
 * Updates a document with a `|@|`-marked snippet and sends an LSP text-document
 * request positioned at the marker.
 *
 * Note that `character` is computed from UTF-16 code unit length (`String.prototype.length`),
 * matching the LSP default position encoding.
 *
 * @param {string} method - LSP method suffix under `textDocument/` (e.g. `"completion"`, `"hover"`, `"definition"`).
 * @param {string} marked - Source text containing a single `|@|` cursor marker.
 * @param {string} [name=src] - Fixture path relative to {@link root}.
 * @returns {Promise<any>} Raw JSON-RPC response from the server.
 */
async function request(method, marked, name = src) {
  const [before, after] = marked.split("|@|");
  assert.notEqual(after, undefined);
  const lines = before.split("\n");
  await update(before + after, name);
  return connection.sendRequest("textDocument/" + method, {
    textDocument: { uri: uri(name) },
    position: { line: lines.length - 1, character: lines.at(-1).length },
  });
}

/**
 * Requests completion items at `|@|` and returns their `label` strings.
 *
 * @param {string} s - Source snippet containing a `|@|` marker.
 * @param {string} [name] - Optional fixture path relative to {@link root}.
 * @returns {Promise<string[]>} Completion item labels.
 */
const labels = async (s, name) =>
  (await request("completion", s, name)).map((c) => c.label);

/**
 * Requests hover documentation at `|@|` and returns its text value (or `""` if absent).
 *
 * @param {string} s - Source snippet containing a `|@|` marker.
 * @returns {Promise<string>} Hover contents text.
 */
const hover = async (s) => (await request("hover", s))?.contents?.value ?? "";

/**
 * Requests a go-to-definition location at `|@|`.
 *
 * @param {string} s - Source snippet containing a `|@|` marker.
 * @returns {Promise<any>} LSP `Location` response.
 */
const definition = (s) => request("definition", s);

/**
 * Asserts that an array contains every expected item, reporting the actual list on failure.
 *
 * @param {string[]} a - Actual array of values.
 * @param {...string} items - Values that must all be present in `a`.
 */
const includes = (a, ...items) =>
  items.forEach((x) => assert.ok(a.includes(x), x + " missing from " + a));

// Verify bundled stdlib navigation: module/group/alias imports, qualified paths,
// hover docs, definitions into `std/*.bf`, error-propagated handles, generics, and Str/Char methods.
test("std imports, grouped aliases, qualified calls, I/O results and constructors", async () => {
  includes(await labels("use std::|@|"), "io", "collections", "fs");
  includes(await labels("use std::{io, |@|}"), "net", "http");
  includes(
    await labels("use std::http\neffect fn main(){ http.|@| }"),
    "get", "head", "options", "post", "put", "patch", "delete", "request_with_ca", "accept_tls", "read_request", "respond",
  );
  includes(
    await labels("use std::io as console\nfn main(){ console.|@| }"),
    "println",
  );
  includes(await labels("fn f(){std::io::|@|}"), "println");
  assert.match(
    await hover("use std::{fs,io}\nfn main(){io.pr|@|intln(2)}"),
    /followed by a newline/,
  );
  assert.match(
    (await definition("use std::io\nfn f(){io.|@|println(0)}")).uri,
    /io.bf$/,
  );
  includes(
    await labels('use std::fs\nfn f(){let handle=fs.open("abc")?\nhandle.|@|}'),
    "read",
    "close",
  );
  includes(await labels("fn f(){Vec.|@|}"), "new", "with_capacity");
  includes(
    await labels("fn f(){let mut v=Vec.new[Str]()\nv.|@|}"),
    "push",
    "get",
  );
  includes(await labels("fn f(){let mut v=Vec.new[Str]()\nv[0].|@|}"), "len");
  includes(
    await labels("fn f(s: Str){s.|@|}"),
    "byte_len", "get", "slice", "iter", "chars",
    "char_indices", "bytes", "char_count", "is_char_boundary",
    "parse", "to_uppercase", "to_lowercase",
  );
  includes(
    await labels("use std::str::{split, find, replace}\nfn f(s: Str){s.|@|}"),
    "split", "find", "replace",
  );
  includes(await labels("fn f(s: Str){s[0].|@|}"), "is_whitespace");
  assert.match(await hover("fn f(s: Str){let c=s[0]\nc|@|}"), /Char/);
  assert.match(await hover("fn f(v:Vec[Int]) {v.pu|@|sh(1)}"), /pub fn push\[T\]\(mut self: Vec\[T\], val: T\)/);
});

// Verify lexical scoping across blocks/loops/match arms, variable shadowing,
// UTF-16 surrogate/multi-byte offset handling, and suppression inside comments/strings.
test("lexical suggestions, incomplete blocks, UTF-16 and shadowing", async () => {
  const names = await labels(
    "fn f(arg: Int){let outer=1\nif true {let hidden=0}\nlet visible=3\n |@| \nlet later=42}",
  );
  includes(names, "arg", "outer", "visible");
  assert.ok(!names.includes("hidden") && !names.includes("later"));
  includes(await labels("fn f(arg: Int){ for item in 0..10 { it|@|"), "item");
  includes(await labels("fn f(){match x { #Ok(value) => { |@| } } }"), "value");
  assert.match(
    await hover(
      'fn f(arg: Int){let x="😀"\nif true {let arg="ok"\narg|@|.len()}}',
    ),
    /Str/,
  );
  assert.match(await hover('fn f(żółć: Int){ "😀 {żó|@|łć}" }'), /Int/);
  assert.deepEqual(
    await labels("fn f(){/* let bad = 1 /* nested */ |@| */}"),
    [],
  );
  assert.deepEqual(await labels('fn f(){ "wrong.|@|here" }'), []);
});

// Verify cross-bundle resolution: aliased imports, re-exports, doc comments,
// optional chaining, opaque type field hiding, and test-only dev dependency visibility.
test("bundles, aliases, re-exports, opacity and method docs", async () => {
  const prefix =
    "use lib::{Point as P, make as create, Show, Distance, hide}\n";
  includes(await labels("use lib::{Point, |@|}"), "make", "Distance");
  assert.ok(!(await labels("use lib::|@|")).includes("hidden"));
  assert.match(
    await hover(prefix + "fn f(){ cre|@|ate() }"),
    /Make a point.\nOrigin is zero/,
  );
  assert.match(await hover(prefix + "fn f(x: Dist|@|ance){}"), /metres/);
  includes(
    await labels(prefix + "fn f(){let pt=create()\npt.|@|}"),
    "x",
    "name",
    "show",
  );
  includes(await labels(prefix + "fn f(p: P?){p?.|@|}"), "show", "name");
  assert.match(
    await hover(prefix + "fn f(p: P){p.sh|@|ow()}"),
    /Display position/,
  );
  assert.match(await hover(prefix + "fn f(){create().|@|x}"), /Horizontal/);
  assert.equal(
    (await definition(prefix + "fn f(){create().|@|x}")).uri,
    uri("dep/src/model.bf"),
  );
  assert.ok(!(await labels(prefix + "fn f(){hide().|@|}")).includes("hidden"));
  assert.ok(!(await labels("use |@|")).includes("helpers"));
  includes(
    await labels("use helpers::|@|", "project/tests/a_test.bf"),
    "helper",
  );
});

// Verify that unsaved edits to local modules immediately refresh hovers, and that
// transparent aliases, associated functions, and UFCS-style free functions chain cleanly.
test("local modules, unsaved edits, transparent aliases, associated and free functions", async () => {
  await update("/// Before\npub fn f() {}", "project/src/a/b.bf");
  assert.match(await hover("use a::b\nfn g(){b.f|@|()}"), /Before/);
  await update("/* After */\npub fn f() {}", "project/src/a/b.bf");
  assert.match(await hover("use a::b\nfn g(){b.f|@|()}"), /After/);
  const prefix =
    'type Foo = {id: Int}\nalias Bar = Foo\nfn Foo.make() -> Foo {Foo{id:1}}\n/// Render.\nfn format(x: Foo) -> Str {""}\n';
  includes(await labels(prefix + "fn f(b:Bar){b.|@|}"), "id", "format");
  assert.match(
    await hover(prefix + "fn f(){Foo.make().for|@|mat()}"),
    /Render/,
  );
  includes(await labels(prefix + "fn f(){Foo.make().format().|@|}"), "len");
});

// Verify virtual `blowfish:` URIs and `blowfish/source` retrieval for `.bfz` archives,
// cycle termination across mutually re-exporting modules, and graceful fallback on missing packages.
test("archived source definitions, missing packages and cyclic re-exports", async () => {
  const code = "use common\nfn f(){ common.arc|@|hived() }";
  assert.match(await hover(code), /Archived/);
  const loc = await definition(code);
  assert.match(loc.uri, /^blowfish:/);
  assert.match(
    await connection.sendRequest("blowfish/source", loc),
    /Archived/,
  );
  write("project/src/c.bf", "pub use d::z\npub fn ok(){}");
  write("project/src/d.bf", "pub use c::z");
  includes(await labels("use c::|@|"), "ok");
  assert.deepEqual(await labels("use missing::|@|"), []);
  includes(await labels("use missing\nfn f(x:Str){x.|@|}"), "len");
});

// Verify local registry version resolution (`1.1.0` latest compatible), lockfile pinning
// (`1.0.0`), SHA-256 tamper rejection, `packages` path overrides, and trust gating.
test("local registries honor lock entries, aliases, checksums and configured sources", async () => {
  const name = "reg/src/main.bf";
  const manifest = {
    name: "demo/registry",
    registries: { default: "../index" },
    dependencies: {
      "demo/normal-lib": { source: { registry: "default", version: "1.0.0" } },
    },
  };
  write("reg/bundle.json", manifest);
  const versions = {};
  for (const [version, fn] of [
    ["1.0.0", "old"],
    ["1.1.0", "current"],
    ["2.0.0", "major"],
  ]) {
    const data = zipSync({
      "bundle.json": strToU8(
        JSON.stringify({ name: "demo/normal-lib", version }),
      ),
      "src/lib.bf": strToU8("pub fn " + fn + "() {}"),
    });
    versions[version] = {
      url: version + ".bfz",
      sha256: require("node:crypto")
        .createHash("sha256")
        .update(data)
        .digest("hex"),
    };
    write("index/" + version + ".bfz", data);
  }
  write("index/demo/normal-lib.json", { name: "demo/normal-lib", versions });
  const get = () => labels("use normal_lib::|@|", name);
  assert.deepEqual(await get(), ["current"]);
  const id = "demo/normal-lib@1.0.0";
  const lock = {
    root: { dependencies: { normal_lib: id } },
    bundles: { [id]: versions["1.0.0"] },
  };
  write("reg/bundle.lock", lock);
  assert.deepEqual(await get(), ["old"]);
  // Corrupt the pinned archive digest to ensure unverified downloads are rejected.
  lock.bundles[id].sha256 = "invalid";
  write("reg/bundle.lock", lock);
  assert.deepEqual(await get(), []);
  write("manual/bundle.json", { name: "demo/normal-lib" });
  write("manual/src/lib.bf", "pub fn manual() {}");
  const configure = (settings) =>
    connection.sendNotification("workspace/didChangeConfiguration", {
      settings,
    });
  await configure({
    trusted: true,
    packages: { "demo/normal-lib": "../manual" },
  });
  assert.deepEqual(await get(), ["manual"]);
  // Untrusted mode disables local package resolution while preserving bundled stdlib support.
  await configure({ trusted: false });
  assert.deepEqual(await get(), []);
  includes(await labels("use std::io\nfn f(){io.|@|}"), "println");
  await configure({ trusted: true });
});

// Verify generic field projection, default interface method lookup, blank-line doc
// comment detachment, and ranged incremental `didChange` updates.
test("incremental edits, default methods, generic field chains and comment boundaries", async () => {
  const header =
    '/// A generic box.\ntype Box[T] = { item:T }\ninterface Read {\n/// Default label.\nfn label(self) -> Str { "x" }\n}\nimpl Read for Box {}\n';
  includes(await labels(header + "fn f(b: Box[Str]){b.item.|@|}"), "len");
  assert.match(
    await hover(header + "fn f(b: Box[Str]){b.lab|@|el()}"),
    /Default label/,
  );
  assert.doesNotMatch(
    await hover("// Detached\n\nalias A|@|bc = Str"),
    /Detached/,
  );
  await update("fn f(arg: Int){arg}");
  await connection.sendNotification("textDocument/didChange", {
    textDocument: { uri: uri(src), version: ++version },
    contentChanges: [
      {
        range: {
          start: { line: 0, character: 10 },
          end: { line: 0, character: 13 },
        },
        text: "Str",
      },
    ],
  });
  const result = await connection.sendRequest("textDocument/hover", {
    textDocument: { uri: uri(src) },
    position: { line: 0, character: 16 },
  });
  assert.match(result.contents.value, /arg: Str/);
});

// Stress-test parser/indexer resilience with the real 1BRC benchmark, 500 local
// bindings, and 120 progressively truncated source prefixes.
test(
  "many edits, unfinished syntax and the repository benchmark",
  { timeout: 20000 },
  async () => {
    const example = fs.readFileSync("../benchmarks/1brc/src/main.bf", "utf8");
    includes(
      await labels(
        example.replace("file.read(block_size)", "file.|@|read(block_size)"),
      ),
      "read",
      "close",
    );
    const many = Array.from(
      { length: 500 },
      (_, i) => "let v" + i + ' = "word"',
    ).join("\n");
    includes(await labels("fn f(){\n" + many + "\n|@|"), "v0", "v499");
    for (let i = 0; i < 120; i++) {
      const fragment = example.slice(0, Math.floor((example.length * i) / 120));
      assert.ok(Array.isArray(await labels(fragment + "|@|")));
    }
  },
);

// Verify live compiler diagnostics: UTF-16 ranges across CRLF and emoji, parse/effect
// errors, warnings, rapid-edit coalescing (final version only), and clearing on `didClose`.
test("compiler diagnostics track unsaved versions, UTF-16 ranges, warnings, fixes and close", async () => {
  const name = "live/edit.bf";
  const prefix = 'fn f() { let emoji = "🐟"\r\n    let x: Int = ';
  await update(prefix + '"🐟" }', name);
  const errors = await report(name);
  const mismatch = errors.find((d) => d.code === "E_TYPE_MISMATCH");
  assert.equal(mismatch.source, "bf");
  assert.equal(mismatch.severity, 1);
  assert.deepEqual(mismatch.range, {
    start: { line: 1, character: 17 },
    end: { line: 1, character: 21 },
  });
  await update("fn f() { let x = ", name);
  includes(
    (await report(name)).map((d) => d.code),
    "E_PARSE_EXPR",
  );
  await update("use std::io\nfn f(){io.println(1)}", name);
  includes(
    (await report(name)).map((d) => d.code),
    "E_EFFECT_IN_PURE_FN",
  );
  await update("fn f() -> Int { let mut n=0\n if true { let n=1 }\n n }", name);
  assert.ok(
    (await report(name)).some(
      (d) => d.code === "W_SHADOW_OUTER_MUT" && d.severity === 2,
    ),
  );
  // Capture the log watermark before firing a burst so only post-burst diagnostics match.
  const from = reports.length;
  for (let i = 0; i < 50; i++)
    await update("fn f() { invalid" + i + " }", name);
  await update("fn f() -> Int { 42 }", name);
  assert.deepEqual(await report(name, from), []);
  // Ensure no delayed diagnostic from the earlier invalid burst overwrites the clean final version.
  const last = version;
  await new Promise((r) => setTimeout(r, 200));
  assert.equal(reports.filter((r) => r.uri === uri(name)).at(-1).version, last);
  await connection.sendNotification("textDocument/didClose", {
    textDocument: { uri: uri(name) },
  });
  open.delete(name);
  await new Promise((r) => setTimeout(r, 50));
  // Closing a document clears its diagnostics with an unversioned notification.
  const closed = reports.filter((r) => r.uri === uri(name)).at(-1);
  assert.equal(closed.version, undefined);
  assert.deepEqual(closed.diagnostics, []);
});

// Verify compiler-backed type inference enriches completions and hover for generic
// return values and structural record literals on unsaved buffers.
test("inference powers generic calls, structural fields and hover on unsaved files", async () => {
  const prefix = "fn id[T](x:T) -> T { x }\nfn f(){\n";
  includes(
    await labels(prefix + 'id(b"hello").|@|}'),
    "len",
    "slice",
    "try_get",
  );
  includes(
    await labels(prefix + 'let v = id({station:"Riga", temp:4})\nv.|@|'),
    "station",
    "temp",
  );
  assert.match(await hover(prefix + 'let v = id(b"hi")\nv|@| }'), /v: Array\[u8\]/);
  includes(await labels(prefix + 'let v = id(b"hi")\nv.sl|@|}'), "slice");
});

// Verify cross-file diagnostic propagation across unsaved dependency edits, reverting
// to disk on `didClose`, filesystem watcher events (with `relatedInformation`), and `.bfz` deps.
test("compiler follows aliases, unsaved dependencies, closed files and watch events", async () => {
  const main = "live/main.bf",
    dep = "live/model.bf";
  write(dep, "pub fn value() -> Int { 4 }");
  await update("use model::{value as read}\nfn f() -> Int { read() }", main);
  const mainVersion = version;
  assert.deepEqual(await report(main), []);
  let from = reports.length;
  await update('pub fn value() -> Str { "abc" }', dep);
  includes(
    (await report(main, from, mainVersion)).map((d) => d.code),
    "E_TYPE_MISMATCH",
  );
  from = reports.length;
  // Closing the dirty dependency restores analysis against the valid on-disk version.
  await connection.sendNotification("textDocument/didClose", {
    textDocument: { uri: uri(dep) },
  });
  open.delete(dep);
  assert.deepEqual(await report(main, from, mainVersion), []);
  from = reports.length;
  write(dep, 'pub fn value() -> Int { "wrong" }');
  await connection.sendNotification("workspace/didChangeWatchedFiles", {
    changes: [{ uri: uri(dep), type: 2 }],
  });
  const issue = (await report(main, from, mainVersion))[0];
  assert.equal(issue.relatedInformation[0].location.uri, uri(dep));
  await update("use common::archived\nfn f() -> Int { archived() }");
  assert.deepEqual(await report(src), []);
});

// Verify that untrusted mode and `diagnostics: false` both clear compiler diagnostics
// while leaving syntactic/type-annotation-driven completions functional.
test("restricted and disabled analysis clears errors and retains syntax completions", async () => {
  for (const settings of [
    { trusted: false },
    { trusted: true, diagnostics: false },
  ]) {
    await connection.sendNotification("workspace/didChangeConfiguration", {
      settings,
    });
    await update("fn f(){ missing }");
    assert.deepEqual(await report(src), []);
    includes(await labels("fn f(a: Array[u8]){ a.|@| }"), "slice");
  }
  await connection.sendNotification("workspace/didChangeConfiguration", {
    settings: { trusted: true },
  });
});

// Measure and report median/p95 edit + inferred-completion latency across 60 edits
// appending a generic probe to the 1BRC benchmark source.
test("compiler completion latency during repeated edits to the 1BRC sample", async (t) => {
  const main = fs.readFileSync("../benchmarks/1brc/src/main.bf", "utf8");
  await update(main);
  assert.deepEqual(await report(src), []);
  const timings = [];
  for (let i = 0; i < 60; i++) {
    const start = performance.now();
    const result = await labels(
      main +
        '\nfn passthrough[T](x:T) -> T { x }\nfn probe(){passthrough(b"' +
        i +
        '").|@|}',
    );
    includes(result, "slice", "try_get");
    timings.push(performance.now() - start);
  }
  timings.sort((a, b) => a - b);
  // Index 30 and 56 of 60 sorted samples correspond to approximate median and p95 latency.
  t.diagnostic(
    "edit + completion median " +
      timings[30].toFixed(2) +
      " ms, p95 " +
      timings[56].toFixed(2) +
      " ms",
  );
});
