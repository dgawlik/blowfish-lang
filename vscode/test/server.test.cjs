const { test, before, after } = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs"),
  path = require("node:path"),
  os = require("node:os");
const { spawn } = require("node:child_process");
const rpc = require("vscode-jsonrpc/node");
const { URI } = require("vscode-uri");
const { zipSync, strToU8 } = require("fflate");

const root = fs.mkdtempSync(path.join(os.tmpdir(), "blowfish editor "));
const uri = (name) => URI.file(path.join(root, name)).toString();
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
const src = "project/src/main.bf";
let server,
  connection,
  version = 0;
const open = new Set();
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
  connection.listen();
  await connection.sendRequest("initialize", {
    processId: process.pid,
    capabilities: {},
    initializationOptions: { trusted: true },
  });
  await connection.sendNotification("initialized", {});
});
after(async () => {
  await connection.sendRequest("shutdown");
  await connection.sendNotification("exit");
  connection.dispose();
  server.kill();
  fs.rmSync(root, { recursive: true, force: true });
});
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
const labels = async (s, name) =>
  (await request("completion", s, name)).map((c) => c.label);
const hover = async (s) => (await request("hover", s))?.contents?.value ?? "";
const definition = (s) => request("definition", s);
const includes = (a, ...items) =>
  items.forEach((x) => assert.ok(a.includes(x), x + " missing from " + a));
test("std imports, grouped aliases, qualified calls, I/O results and constructors", async () => {
  includes(await labels("use std::|@|"), "io", "collections", "fs");
  includes(await labels("use std::{io, |@|}"), "net");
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
  assert.match(await hover("fn f(v:Vec[Int]) {v.pu|@|sh(1)}"), /value: Int/);
});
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
  await configure({ trusted: false });
  assert.deepEqual(await get(), []);
  includes(await labels("use std::io\nfn f(){io.|@|}"), "println");
  await configure({ trusted: true });
});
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
