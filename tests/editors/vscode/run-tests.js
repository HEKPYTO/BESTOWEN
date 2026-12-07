const fs = require("fs");
const os = require("os");
const path = require("path");
const { runTests } = require("@vscode/test-electron");

async function main() {
  const extensionDevelopmentPath = path.resolve(__dirname);
  const extensionTestsPath = path.resolve(__dirname, "test/suite/index.js");
  const fixture = path.resolve(__dirname, "../fixture");
  const tmp = fs.mkdtempSync(path.join(os.tmpdir(), "bestowen-vscode-"));
  const userDataDir = path.join(tmp, "user-data");
  const extensionsDir = path.join(tmp, "extensions");
  const caller = path.join(fixture, "lib/caller.ex");
  fs.mkdirSync(path.join(userDataDir, "User"), { recursive: true });
  fs.writeFileSync(
    path.join(userDataDir, "User", "settings.json"),
    JSON.stringify({ "bestowen.trace.server": "verbose" })
  );
  const options = {
    extensionDevelopmentPath,
    extensionTestsPath,
    launchArgs: [
      fixture,
      caller,
      "--disable-workspace-trust",
      "--skip-welcome",
      "--skip-release-notes",
      "--disable-gpu",
      "--no-sandbox",
      "--disable-crash-reporter",
      "--user-data-dir=" + userDataDir,
      "--extensions-dir=" + extensionsDir,
    ],
  };
  const installed = [
    "/Applications/Visual Studio Code.app/Contents/MacOS/Electron",
    "/Applications/Visual Studio Code.app/Contents/MacOS/Code",
  ].find((p) => fs.existsSync(p));
  if (process.env.VSCODE_EXECUTABLE_PATH) {
    options.vscodeExecutablePath = process.env.VSCODE_EXECUTABLE_PATH;
  } else if (installed) {
    options.vscodeExecutablePath = installed;
  } else {
    options.version = process.env.VSCODE_VERSION || "1.146.0";
  }
  console.log("VSCODE tmp profile: " + tmp);
  console.log("VSCODE executable/version: " +
    (process.env.VSCODE_EXECUTABLE_PATH || options.vscodeExecutablePath || options.version));
  const resultPath = process.env.EDITORS_RESULT_JSON ||
    path.resolve(__dirname, "../vscode-result.json");
  const started = Date.now();
  const watcher = setInterval(() => {
    if (fs.existsSync(resultPath)) {
      try {
        const result = JSON.parse(fs.readFileSync(resultPath, "utf8"));
        if (result.ok === true) {
          clearInterval(watcher);
          process.exit(0);
        }
        if (result.ok === false) {
          clearInterval(watcher);
          process.exit(1);
        }
      } catch (error) {
        // Result is mid-write; retry.
      }
    }
    if (Date.now() - started > 120000) {
      clearInterval(watcher);
      process.exit(1);
    }
  }, 250);
  await runTests(options);
}

main().then(
  () => process.exit(0),
  (error) => {
    console.error("VSCode tests failed", error);
    process.exit(1);
  }
);
