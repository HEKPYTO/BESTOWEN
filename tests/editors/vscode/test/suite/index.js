const fs = require("fs");
const path = require("path");
const vscode = require("vscode");

const fixture = path.resolve(__dirname, "../../../fixture");
const caller = path.join(fixture, "lib/caller.ex");
const greeter = path.join(fixture, "lib/greeter.ex");
const outPath =
  process.env.EDITORS_RESULT_JSON ||
  path.resolve(__dirname, "../../../vscode-result.json");

function dbg(msg) {
  const line = new Date().toISOString() + " " + msg + "\n";
  try { fs.appendFileSync(outPath + ".log", line); } catch (e) { /* ignore */ }
  console.log("BESTOWEN-SUITE " + msg);
}

function findInFile(file, needle, fromIndex) {
  const lines = fs.readFileSync(file, "utf8").split("\n");
  const start = fromIndex || 0;
  for (const [i, line] of lines.entries()) {
    if (i >= start) {
      const at = line.indexOf(needle);
      if (at >= 0) return { line: i, character: at };
    }
  }
  throw new Error("not found: " + needle + " in " + file);
}

function sleep(ms) {
  return new Promise((resolve) => setTimeout(resolve, ms));
}

async function poll(command, args, accept) {
  let last;
  for (let attempt = 0; attempt !== 24; attempt++) {
    try {
      const result = await Promise.race([
        vscode.commands.executeCommand(command, ...args),
        sleep(8000).then(() => { throw new Error("timeout"); }),
      ]);
      last = result;
      dbg(command + " attempt=" + attempt + " result=" + String(JSON.stringify(result)).slice(0, 300));
      if (accept(result)) return result;
    } catch (error) {
      last = String(error);
      dbg(command + " attempt=" + attempt + " error=" + last);
    }
    await sleep(500);
  }
  return last;
}

function locItems(result) {
  if (!result) return [];
  const list = Array.isArray(result) ? result : [result];
  return list.map((item) => {
    if (item.targetUri) {
      return { uri: item.targetUri.toString(), range: item.targetRange || item.targetSelectionRange };
    }
    return { uri: item.uri.toString(), range: item.range };
  });
}

function flattenSymbols(symbols, acc) {
  const out = acc || [];
  for (const sym of symbols || []) {
    out.push(sym.name);
    if (sym.children) flattenSymbols(sym.children, out);
  }
  return out;
}

async function run() {
  dbg("run started");
  const problems = [];
  const check = (ok, msg) => { if (!ok) problems.push(msg); };
  const callLine = fs.readFileSync(caller, "utf8").split("\n");
  let callPos = null;
  callLine.forEach((line, i) => {
    const at = line.indexOf("Greeter.greet");
    if (at >= 0) callPos = { line: i, character: line.indexOf("greet", at) };
  });
  const defPos = findInFile(greeter, "def greet");
  const shoutPos = findInFile(greeter, "greet()");
  const ext = vscode.extensions.getExtension("bestowen-local.bestowen-editors-fixture");
  check(Boolean(ext), "extension not found");
  const callerUri = vscode.Uri.file(caller);
  const findDoc = () => vscode.workspace.textDocuments.find(
    (d) => d.uri.toString() === callerUri.toString());
  let doc = findDoc();
  if (!doc) {
    const opening = vscode.workspace.openTextDocument(callerUri);
    opening.catch(() => undefined);
    doc = await Promise.race([opening, sleep(20000).then(() => findDoc())]);
  }
  dbg("document opened: " + Boolean(doc));
  if (doc && doc.languageId !== "elixir") {
    await vscode.languages.setTextDocumentLanguage(doc, "elixir");
  }
  dbg("language=" + (doc ? doc.languageId : "none"));
  dbg("activating extension");
  if (ext) await ext.activate();
  dbg("extension activated");
  if (doc) {
    await Promise.race([
      vscode.window.showTextDocument(doc),
      sleep(10000).then(() => undefined),
    ]).catch(() => undefined);
  }
  const uri = doc.uri;
  const pos = new vscode.Position(callPos.line, callPos.character + 1);
  const symbolsResult = await poll(
    "vscode.executeDocumentSymbolProvider", [uri],
    (r) => Boolean(r) && r.length !== 0);
  const names = flattenSymbols(Array.isArray(symbolsResult) ? symbolsResult : []);
  for (const want of ["Fixture.Caller", "welcome", "again"]) {
    check(names.includes(want), "documentSymbol missing " + want + " in " + names.join(","));
  }
  const defResult = await poll(
    "vscode.executeDefinitionProvider", [uri, pos],
    (r) => Boolean(r) && r.length !== 0);
  const defs = locItems(defResult);
  check(defs.length === 1, "definition count=" + defs.length + " raw=" + JSON.stringify(defResult));
  const def = defs[0] || {};
  const defRange = def.range || {};
  check(def.uri === vscode.Uri.file(greeter).toString(),
    "definition uri=" + def.uri);
  check(defRange.start !== undefined && defRange.start.line === defPos.line,
    "definition line=" + JSON.stringify(defRange.start) + " want " + defPos.line);
  check(defRange.start !== undefined && defRange.start.character === defPos.character,
    "definition char=" + JSON.stringify(defRange.start) + " want " + defPos.character);
  const refResult = await poll(
    "vscode.executeReferenceProvider",
    [uri, pos, { includeDeclaration: false }],
    (r) => Boolean(r) && r.length !== 0);
  const refs = locItems(refResult);
  const refSummary = refs.map((r) => {
    const file = r.uri.split("/").pop();
    return file + ":" + r.range.start.line + ":" + r.range.start.character + "-" + r.range.end.character;
  }).sort();
  const wantRefs = [
    "caller.ex:" + callPos.line + ":" + callPos.character + "-" + (callPos.character + 5),
    "greeter.ex:" + shoutPos.line + ":" + shoutPos.character + "-" + (shoutPos.character + 5),
  ].sort();
  check(JSON.stringify(refSummary) === JSON.stringify(wantRefs),
    "references=" + refSummary.join(",") + " want " + wantRefs.join(","));
  const hoverResult = await poll(
    "vscode.executeHoverProvider", [uri, pos],
    (r) => Boolean(r) && r.length !== 0);
  const hoverTexts = [];
  for (const hover of hoverResult || []) {
    for (const part of hover.contents || []) {
      hoverTexts.push(typeof part === "string" ? part : part.value || String(part));
    }
  }
  const hoverText = hoverTexts.join("\n");
  check(hoverText.includes("Fixture.Greeter.greet/1"), "hover missing signature: " + hoverText);
  check(hoverText.includes("Greets a person by name"), "hover missing @doc: " + hoverText);
  check(!hoverText.includes("Greets people."), "hover quoted moduledoc: " + hoverText);
  const result = {
    client: "vscode",
    version: vscode.version,
    server: process.env.BESTOWEN_SERVER || "(extension default)",
    fixture,
    callPosition: callPos,
    definitionPosition: defPos,
    documentSymbols: names,
    definition: defs[0] || null,
    references: refs,
    referenceSummary: refSummary,
    hover: hoverText,
    ok: problems.length === 0,
    problems,
  };
  fs.mkdirSync(path.dirname(outPath), { recursive: true });
  fs.writeFileSync(outPath, JSON.stringify(result, null, 2) + "\n");
  console.log("BESTOWEN-EDITORS-RESULT " + JSON.stringify(result));
  if (problems.length) throw new Error(problems.join("; "));
}

module.exports = { run };
