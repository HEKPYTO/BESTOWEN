const vscode = require("vscode");
const { LanguageClient, TransportKind } = require("vscode-languageclient/node");

async function activate(context) {
  const serverPath =
    process.env.BESTOWEN_SERVER ||
    context.asAbsolutePath("../../../target/release/bestowen");
  const serverOptions = { command: serverPath, transport: TransportKind.stdio };
  const clientOptions = {
    documentSelector: [{ scheme: "file", language: "elixir" }],
    synchronize: {
      fileEvents: vscode.workspace.createFileSystemWatcher("**/*.ex"),
    },
  };
  const client = new LanguageClient(
    "bestowen",
    "Bestowen",
    serverOptions,
    clientOptions
  );
  activeClient = client;
  context.subscriptions.push(client);
  await Promise.race([
    client.start().catch((error) => console.error("bestowen client failed", error)),
    new Promise((resolve) => setTimeout(resolve, 30000)),
  ]);
  return client;
}

function deactivate() {
  return activeClient ? activeClient.stop() : undefined;
}

module.exports = { activate, deactivate };
