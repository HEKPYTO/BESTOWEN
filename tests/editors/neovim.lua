-- Real Neovim LSP client harness against tests/editors/fixture.
-- Run: nvim --headless -u NONE -l tests/editors/neovim.lua
-- Env: BESTOWEN_SERVER, EDITORS_RESULT_JSON (defaults relative to this file)
local script = debug.getinfo(1, "S").source:sub(2)
local dir = vim.fn.fnamemodify(vim.fn.fnamemodify(script, ":h"), ":p"):gsub("/$", "")
local repo = vim.fn.fnamemodify(dir, ":h:h")
local fixture = dir .. "/fixture"
local server = vim.env.BESTOWEN_SERVER or (repo .. "/target/release/bestowen")
local out_path = vim.env.EDITORS_RESULT_JSON or (dir .. "/neovim-result.json")
local problems = {}
local function check(cond, msg)
  if not cond then table.insert(problems, msg) end
  return cond
end
local function lines_of(path)
  return vim.fn.readfile(path)
end
local function find_pos(path, needle, from_fn)
  for i, l in ipairs(lines_of(path)) do
    local s = l:find(needle, 1, true)
    if s and (not from_fn or from_fn(l)) then
      return { line = i - 1, character = s - 1 }
    end
  end
  error("not found: " .. needle .. " in " .. path)
end
local caller = fixture .. "/lib/caller.ex"
local greeter = fixture .. "/lib/greeter.ex"
local call_pos = find_pos(caller, "greet", function(l) return l:find("Greeter%.greet") ~= nil end)
local def_pos = find_pos(greeter, "greet", function(l) return l:find("^%s*def greet") ~= nil end)
vim.cmd.edit(vim.fn.fnameescape(caller))
local bufnr = vim.api.nvim_get_current_buf()
local def_pos = find_pos(greeter, "def greet", nil)
local client_id = vim.lsp.start({
  name = "bestowen",
  cmd = { server },
  root_dir = fixture,
}, { bufnr = bufnr })
if not check(client_id ~= nil, "vim.lsp.start returned nil") then
  vim.fn.writefile({ vim.json.encode({ client = "neovim", ok = false, problems = problems }) }, out_path)
  os.exit(1)
end
local client = vim.lsp.get_client_by_id(client_id)
local function req(method, params, timeout_ms)
  local done, result, err = false, nil, nil
  local ok, _ = client:request(method, params, function(e, r)
    err, result, done = e, r, true
  end, bufnr)
  if not ok then return nil, "request refused" end
  vim.wait(timeout_ms or 15000, function() return done end, 50)
  if not done then return nil, "timeout: " .. method end
  if err then return nil, vim.inspect(err) end
  return result, nil
end
local function req_retry(method, params)
  local result, err
  for _ = 1, 60 do
    result, err = req(method, params, 5000)
    if result ~= nil then return result, nil end
    vim.wait(250, function() return false end)
  end
  return nil, err
end
local function locs(result)
  local out = {}
  if result == nil then return out end
  if result.uri then table.insert(out, result) end
  if result.targetUri then
    table.insert(out, { uri = result.targetUri, range = result.targetRange or result.targetSelectionRange })
  end
  for _, v in ipairs(result) do
    if v.uri then table.insert(out, v) elseif v.targetUri then
      table.insert(out, { uri = v.targetUri, range = v.targetRange or v.targetSelectionRange })
    end
  end
  return out
end
local function symbol_names(symbols, acc)
  acc = acc or {}
  for _, s in ipairs(symbols or {}) do
    table.insert(acc, s.name)
    if s.children then symbol_names(s.children, acc) end
    if s.location and s.location.uri then table.insert(acc, s.name) end
  end
  return acc
end
local function has(list, v)
  for _, x in ipairs(list) do if x == v then return true end end
  return false
end
local wait_ok = vim.wait(15000, function() return client.initialized == true end, 100)
check(wait_ok, "client never initialized")
local caps = client.server_capabilities or {}
for _, k in ipairs({ "definitionProvider", "referencesProvider", "hoverProvider", "documentSymbolProvider" }) do
  check(caps[k] == true, "missing capability " .. k)
end
local symbols, serr = req_retry("textDocument/documentSymbol", { textDocument = { uri = vim.uri_from_bufnr(bufnr) } })
check(symbols ~= nil, "documentSymbol failed: " .. tostring(serr))
local names = symbol_names(symbols)
for _, n in ipairs({ "Fixture.Caller", "welcome", "again" }) do
  check(has(names, n), "documentSymbol missing " .. n .. " in " .. table.concat(names, ","))
end
local def_res, derr = req_retry("textDocument/definition", { textDocument = { uri = vim.uri_from_bufnr(bufnr) }, position = call_pos })
local dl = locs(def_res)
check(#dl == 1, "definition count=" .. #dl .. " err=" .. tostring(derr))
local def_uri = dl[1] and dl[1].uri or ""
local def_range = dl[1] and dl[1].range or { start = {} }
check(def_uri == vim.uri_from_fname(greeter), "definition uri=" .. def_uri)
check(def_range.start.line == def_pos.line, "definition line=" .. tostring(def_range.start.line) .. " want " .. def_pos.line)
check(def_range.start.character == def_pos.character, "definition char=" .. tostring(def_range.start.character) .. " want " .. def_pos.character)
local ref_res, rerr = req_retry("textDocument/references", {
  textDocument = { uri = vim.uri_from_bufnr(bufnr) }, position = call_pos,
  context = { includeDeclaration = false },
})
local refs = locs(ref_res)
check(#refs == 2, "references count=" .. #refs .. " err=" .. tostring(rerr) .. " " .. vim.inspect(refs))
local ref_summary = {}
for _, r in ipairs(refs) do
  table.insert(ref_summary, vim.fn.fnamemodify(vim.uri_to_fname(r.uri), ":t") .. ":" .. r.range.start.line .. ":" .. r.range.start.character .. "-" .. r.range["end"].character)
end
table.sort(ref_summary)
local expect_refs = {
  "caller.ex:" .. call_pos.line .. ":" .. call_pos.character .. "-" .. (call_pos.character + 5),
}
local shout_pos = find_pos(greeter, "greet()", nil)
table.insert(expect_refs, "greeter.ex:" .. shout_pos.line .. ":" .. shout_pos.character .. "-" .. (shout_pos.character + 5))
table.sort(expect_refs)
check(table.concat(ref_summary, ",") == table.concat(expect_refs, ","), "references=" .. table.concat(ref_summary, ",") .. " want " .. table.concat(expect_refs, ","))
local hover, herr = req_retry("textDocument/hover", { textDocument = { uri = vim.uri_from_bufnr(bufnr) }, position = call_pos })
local hover_text = ""
if hover and hover.contents then
  if hover.contents.value then hover_text = hover.contents.value
  elseif hover.contents[1] and hover.contents[1].value then hover_text = hover.contents[1].value end
end
check(hover_text:find("Fixture%.Greeter%.greet/1", 1, false) ~= nil, "hover missing signature: " .. hover_text .. " err=" .. tostring(herr))
check(hover_text:find("Greets a person by name", 1, true) ~= nil, "hover missing @doc: " .. hover_text)
check(hover_text:find("Greets people%.", 1, false) == nil, "hover quoted moduledoc: " .. hover_text)
local result = {
  client = "neovim", version = tostring(vim.version()),
  server = server, fixture = fixture, call_position = call_pos, definition_position = def_pos,
  capabilities = { definitionProvider = caps.definitionProvider, referencesProvider = caps.referencesProvider, hoverProvider = caps.hoverProvider, documentSymbolProvider = caps.documentSymbolProvider },
  documentSymbols = names,
  definition = dl[1], references = refs, reference_summary = ref_summary, hover = hover_text,
  ok = #problems == 0, problems = problems,
}
vim.fn.writefile({ vim.json.encode(result) }, out_path)
print(vim.inspect(result))
vim.lsp.stop_client(client_id)
if #problems > 0 then os.exit(1) end
os.exit(0)
