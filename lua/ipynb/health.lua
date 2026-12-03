local M = {}

local function last_line(value)
  if not value then
    return nil
  end

  return tostring(value):gsub("%s+$", ""):match("([^\n]+)$")
end

local function report_command(label, command, required)
  if type(command) ~= "string" or command == "" then
    if required then
      vim.health.error(label .. " is not configured")
    else
      vim.health.info(label .. " is disabled")
    end
    return false
  end

  if vim.fn.executable(command) == 1 then
    vim.health.ok(label .. ": " .. command)
    return true
  end

  if required then
    vim.health.error(label .. " was not found: " .. command)
  else
    vim.health.warn(label .. " was not found: " .. command)
  end
  return false
end

local function report_module(label, module, required)
  local ok, error_message = pcall(require, module)
  if ok then
    vim.health.ok(label .. " is available")
    return true
  end

  local message = label .. " is unavailable"
  local detail = last_line(error_message)
  if detail then
    message = message .. ": " .. detail
  end
  if required then
    vim.health.error(message)
  else
    vim.health.warn(message)
  end
  return false
end

local function probe_imports(interpreter, modules)
  local script = [[
import importlib, json, sys

checks = {}
for name in sys.argv[1:]:
    try:
        importlib.import_module(name)
        checks[name] = True
    except Exception as error:
        checks[name] = f"{type(error).__name__}: {error}"

if checks.get("jupytext") is True:
    try:
        from jupytext import __version__
        from packaging.version import Version
        if Version(__version__) >= Version("1.19.6"):
            checks["version"] = __version__
    except Exception:
        pass
print(json.dumps(checks))
]]
  local command = vim.list_extend({ interpreter, "-c", script }, modules)
  local ok, result = pcall(function() return vim.system(command, { text = true }):wait() end)
  if not ok then return { error = tostring(result) } end
  if result.code == 0 then
    local decoded, imports = pcall(vim.json.decode, last_line(result.stdout) or "")
    if decoded and type(imports) == "table" then return imports end
  end
  return { error = last_line(result.stderr) or last_line(result.stdout) or "Python checks returned no result" }
end

local function report_import(imports, label, module)
  local result = imports[module]
  if result == true then
    vim.health.ok(label .. " imports")
    return true
  end

  local message = label .. " failed to import"
  local detail = last_line(result or imports.error)
  if detail then
    message = message .. ": " .. detail
  end
  vim.health.error(message)
  return false
end

local function report_parser(language)
  if not vim.treesitter or not vim.treesitter.language then
    vim.health.error("treesitter is unavailable")
    return false
  end

  local ok = pcall(vim.treesitter.language.inspect, language)
  if ok then
    vim.health.ok("treesitter parser: " .. language)
    return true
  end

  vim.health.error("treesitter parser is missing: " .. language)
  return false
end

local function report_ipynb_commands()
  local missing = {}
  for _, command in ipairs({ "IpynbInit", "IpynbEnterOutput", "IpynbHideOutput", "IpynbImportOutput", "IpynbExportOutput" }) do
    if vim.fn.exists(":" .. command) ~= 2 then
      table.insert(missing, command)
    end
  end

  if #missing == 0 then
    vim.health.ok("ipynb commands are available")
    local function registered(name)
      return vim.fn.exists("*" .. name) == 1 or vim.fn.exists("#FuncUndefined#" .. name) == 1
    end
    if not registered("IpynbNotebookRead") or not registered("IpynbNotebookWrite") then
      vim.health.error("Rust notebook I/O is not registered; call require('ipynb').setup() and restart Neovim")
    end
    return true
  end

  vim.health.error("ipynb commands are missing: " .. table.concat(missing, ", "))
  return false
end

function M.check()
  vim.health.start("ipynb.nvim")
  if vim.fn.has("nvim-0.12") == 0 then
    vim.health.error("neovim 0.12 or newer is required by the bundled dependency setup")
  end

  local ok, ipynb = pcall(require, "ipynb")
  if not ok then
    vim.health.error("ipynb.nvim could not be loaded: " .. tostring(ipynb))
    return
  end

  local options = ipynb.options or {}
  local python = options.python or "python3"
  local jupytext = options.jupytext or "jupytext"
  local buf = vim.api.nvim_get_current_buf()
  if not vim.api.nvim_buf_get_name(buf):match("%.ipynb$") then buf = vim.fn.bufnr("#") end
  local project = buf >= 0 and vim.api.nvim_buf_is_valid(buf) and vim.api.nvim_buf_get_name(buf):match("%.ipynb$")
    and require("ipynb.project").resolve(buf, options) or {}
  local kernel_python = options.kernel_python or project.python
  local root = vim.fn.fnamemodify(debug.getinfo(1, "S").source:sub(2), ":h:h:h")
  local binary = options.binary or root .. "/native/target/release/ipynb-engine"
  if vim.fn.executable(binary) == 1 then
    vim.health.ok("Rust notebook engine: " .. binary)
  else
    vim.health.error("Rust engine is missing: " .. binary .. ". Run :IpynbInstall, then restart Neovim.")
  end

  local python_ok = report_command("python", python, true)
  local imports = python_ok and probe_imports(python, { "ipykernel", "jupyter_client", "jupytext", "nbformat" })
  report_command("jupytext", jupytext, true)
  if options.auto_setup ~= false then report_command("uv (automatic project setup)", "uv", true) end
  if kernel_python then
    if report_command("project kernel python", kernel_python, true) then
      local project_imports = kernel_python == python and imports or probe_imports(kernel_python, { "ipykernel" })
      report_import(project_imports, "project ipykernel", "ipykernel")
    end
    vim.health.info("Project working directory: " .. (project.cwd or "unknown"))
  elseif project.error then
    vim.health.warn(project.error)
  else
    vim.health.info("Open a notebook and use :IpynbInfo to check its execution environment")
  end

  report_ipynb_commands()
  report_module("jupytext neovim plugin", "jupytext", true)
  report_module("quarto", "quarto", true)
  report_module("otter", "otter", true)

  for _, parser in ipairs({ "markdown", "markdown_inline", "python" }) do
    report_parser(parser)
  end

  if imports then
    for _, dependency in ipairs({
      { "ipykernel", "ipykernel" },
      { "jupyter client", "jupyter_client" },
      { "jupytext python package", "jupytext" },
      { "nbformat", "nbformat" },
    }) do
      report_import(imports, dependency[1], dependency[2])
    end
    vim.health.info("Notebook JSON uses Rust serde_json; the helper does not use Neovim's Python host")
    if imports.version then
      vim.health.ok("Jupytext " .. imports.version)
    else
      vim.health.error("Jupytext 1.19.6 or newer is required. Run :IpynbInstall or update the custom helper environment.")
    end
  end

  if options.images and #vim.api.nvim_list_uis() > 0 then
    report_command("imagemagick", "magick", true)
    report_module("image.nvim", "image", true)
  else
    vim.health.info("image output is disabled or this session is headless")
  end
end

return M
