// A VS Code host with no workspace or active editor. The language client itself
// and its dependencies must come from the VSIX.
const commands = new Map();
const messages = [];
const lines = [];
const channel = {
  appendLine: (line) => lines.push(line),
  show: (preserveFocus) => { channel.shown = { preserveFocus }; },
  dispose: () => { channel.disposed = true; },
};
const subscribe = () => ({ dispose() {} });

module.exports = {
  // Base classes extended by vscode-languageclient at module load.
  CallHierarchyItem: class {},
  CancellationError: class extends Error {},
  CodeAction: class {},
  CodeLens: class {},
  CompletionItem: class {},
  Diagnostic: class {},
  DocumentLink: class {},
  InlayHint: class {},
  SymbolInformation: class {},
  TypeHierarchyItem: class {},

  commands: {
    registerCommand(id, handler) {
      if (commands.has(id)) throw new Error("Duplicate command " + id);
      commands.set(id, handler);
      return { dispose: () => commands.delete(id) };
    },
  },
  window: {
    createOutputChannel: () => channel,
    onDidChangeActiveTextEditor: subscribe,
    showInformationMessage: async (message) => { messages.push(message); },
  },
  workspace: {
    textDocuments: [],
    onDidOpenTextDocument: subscribe,
    onDidChangeConfiguration: subscribe,
  },
  observed: { commands, messages, lines, channel },
};
