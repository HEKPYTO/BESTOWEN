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
      "--disable-extensions",
      "--disable-crash-reporter",
      "--user-data-dir=" + userDataDir,
      "--extensions-dir=" + extensionsDir,
    ],
  };
  if (process.env.VSCODE_EXECUTABLE_PATH) {
    options.vscodeExecutablePath = process.env.VSCODE_EXECUTABLE_PATH;
  } else {
    options.version = process.env.VSCODE_VERSION || "1.146.0";
  }
  console.log("VSCODE tmp profile: " + tmp);
  console.log("VSCODE executable/version: " +
    (process.env.VSCODE_EXECUTABLE_PATH || options.version));
  await runTests(options);
}

main().then(
  () => process.exit(0),
  (error) => {
    console.error("VSCode tests failed", error);
    process.exit(1);
  }
);
