local M = {}

local namespace = vim.api.nvim_create_namespace("ipynb-markdown")
local highlight_query
local window_options = {}
local display_options = { "conceallevel", "concealcursor", "foldexpr", "foldtext" }

local function restore_window(win, buf)
  local saved = window_options[win]
  if not saved or saved.buf ~= buf then return end
  for _, option in ipairs(display_options) do vim.wo[win][0][option] = saved[option] end
  window_options[win] = nil
end

function M.start_highlight(buf)
  if buf == nil or buf == 0 then buf = vim.api.nvim_get_current_buf() end
  local active = vim.treesitter.highlighter.active[buf]
  if active and active.ipynb_fences then return end
  if not highlight_query then
    local parts = {}
    for _, path in ipairs(vim.treesitter.query.get_files("markdown", "highlights")) do
      parts[#parts + 1] = table.concat(vim.fn.readfile(path), "\n")
    end
    highlight_query = table.concat(parts, "\n")
      :gsub("(%(fenced_code_block_delimiter%) @markup%.raw%.block%s*)%(%#set!%s+conceal%s+\"\"%)", "%1")
      :gsub("(%(language%) @label%s*)%(%#set!%s+conceal%s+\"\"%)", "%1")
    -- Concealed fence rows also hide their borders and anchored virtual output.
    highlight_query = highlight_query:gsub('%(%#set!%s+conceal_lines%s+""%)', "")
  end
  local parser = assert(vim.treesitter.get_parser(buf, "markdown"))
  local restore_syntax = active and vim.g.syntax_on == 1
  -- Replacing a Tree-sitter highlighter does not need a temporary Vim syntax reload.
  vim.api.nvim_cmd({ cmd = "lua", args = { ("vim.treesitter.stop(%d)"):format(buf) }, mods = { noautocmd = true } }, {})
  local ok, highlighter = pcall(vim.treesitter.highlighter.new, parser, { queries = { markdown = highlight_query } })
  if not ok then
    if restore_syntax then
      vim.api.nvim_buf_call(buf, function()
        vim.api.nvim_exec_autocmds("FileType", { group = "syntaxset", buffer = buf, modeline = false })
      end)
    end
    error(highlighter)
  end
  highlighter.ipynb_fences = true
end

local bullet_cycle = { "●", "○", "■", "□", "◆", "◇" }

local language_names = {
  bash = "Bash",
  cpp = "C++",
  javascript = "JavaScript",
  js = "JavaScript",
  json = "JSON",
  julia = "Julia",
  lua = "Lua",
  markdown = "Markdown",
  md = "Markdown",
  python = "Python",
  py = "Python",
  rust = "Rust",
  sh = "Shell",
  sql = "SQL",
  toml = "TOML",
  ts = "TypeScript",
  typescript = "TypeScript",
  yaml = "YAML",
  yml = "YAML",
  zsh = "Zsh",
}

local syntax_groups = {
  "IpyNotebookFrontmatterFence",
  "IpyNotebookHeadingMarker",
  "IpyNotebookListMarker",
}

local function language_label(lang)
  local normalized = (lang or "text"):lower()
  local name = language_names[normalized] or normalized:gsub("^%l", string.upper)
  return " " .. name .. " "
end

local function text_width(bufnr)
  local width
  for _, win in ipairs(vim.fn.win_findbuf(bufnr)) do
    local info = vim.fn.getwininfo(win)[1]
    local available = math.max(2, info.width - info.textoff)
    width = width and math.min(width, available) or available
  end
  return width or math.max(2, vim.o.columns)
end

local function border(left, right, label, width)
  local text = left .. label
  while vim.fn.strdisplaywidth(text) > width - 1 do
    text = vim.fn.strcharpart(text, 0, vim.fn.strchars(text) - 1)
  end
  return {
    { text, label == "" and "IpyNotebookCodeBorder" or "IpyNotebookCodeLabel" },
    { string.rep("─", width - 1 - vim.fn.strdisplaywidth(text)) .. right, "IpyNotebookCodeBorder" },
  }
end

local function setup_highlights()
  local links = {
    ListBullet = { "RenderMarkdownBullet", "Special" },
    TaskUnchecked = { "DiagnosticWarn", "WarningMsg" },
    TaskChecked = { "DiagnosticOk", "String" },
    OrderedList = { "RenderMarkdownBullet", "Special" },
  }
  for level = 1, 6 do links["Heading" .. level] = { "RenderMarkdownH" .. level, "Title" } end
  for name, groups in pairs(links) do
    vim.api.nvim_set_hl(0, "IpyNotebook" .. name, {
      link = vim.fn.hlexists(groups[1]) == 1 and groups[1] or groups[2],
    })
  end
end

local highlight_group = vim.api.nvim_create_augroup("ipynb-markdown-highlights", { clear = true })
vim.api.nvim_create_autocmd("ColorScheme", { group = highlight_group, callback = setup_highlights })

local function setup_syntax(bufnr, reveal_fences, force, integration)
  local renderer = integration and ":integration" or ":native"
  local syntax_state = (reveal_fences and "reveal" or "conceal") .. renderer
  local previous = vim.b[bufnr].ipynb_markdown_syntax_state
  if not force and previous == syntax_state then return end
  if not force and previous and vim.endswith(previous, renderer) then
    vim.b[bufnr].ipynb_markdown_syntax_state = syntax_state
    return
  end
  vim.api.nvim_buf_call(bufnr, function()
    for _, group in ipairs(syntax_groups) do
      if vim.fn.hlexists(group) == 1 then vim.cmd("silent! syntax clear " .. group) end
    end

    if not integration then
      vim.cmd([[syntax match IpyNotebookHeadingMarker /\v^\s*#+\s+/ conceal]])
      vim.cmd([[syntax match IpyNotebookListMarker /\v^\s*(([-*+])|(\d+[.)]))\s+(\[[ xX-]\]\s+)?/ conceal]])
    end
  end)
  vim.b[bufnr].ipynb_markdown_syntax_state = syntax_state
end

local function list_level(line)
  local indent = line:match("^(%s*)") or ""
  indent = indent:gsub("\t", "  ")
  return math.floor(#indent / 2)
end

local function bullet_symbol(level)
  return bullet_cycle[(level % #bullet_cycle) + 1]
end

local function list_overlay(line)
  local indent = line:match("^(%s*)") or ""
  local expanded_indent = indent:gsub("\t", "  ")
  local level = list_level(line)

  local ordered = line:match("^%s*(%d+[.)])%s+")
  if ordered then
    return #expanded_indent, ordered .. " ", "IpyNotebookOrderedList"
  end

  local task_state = line:match("^%s*[-*+]%s+%[([ xX-])%]%s+")
  if task_state then
    if task_state == "x" or task_state == "X" then
      return #expanded_indent, "☑ ", "IpyNotebookTaskChecked"
    end
    return #expanded_indent, "☐ ", "IpyNotebookTaskUnchecked"
  end

  if line:match("^%s*[-*+]%s+") then
    return #expanded_indent, bullet_symbol(level) .. " ", "IpyNotebookListBullet"
  end
end

local function clear(bufnr)
  vim.api.nvim_buf_clear_namespace(bufnr, namespace, 0, -1)
end

local function render_code_line(bufnr, row, line)
  -- Fixed-column indent guides can paint over the inline rail.
  if line:match("^%s+") then
    vim.api.nvim_buf_set_extmark(bufnr, namespace, row, 0, {
      virt_text = { { "│", "IpyNotebookCodeBorder" } },
      virt_text_pos = "overlay",
      virt_text_win_col = 0,
      virt_text_repeat_linebreak = true,
      hl_mode = "replace",
      priority = 300,
    })
  end
  vim.api.nvim_buf_set_extmark(bufnr, namespace, row, 0, {
    end_row = row + 1,
    end_col = 0,
    hl_group = "IpyNotebookCodeBlock",
    hl_eol = true,
    virt_text = { { "│ ", "IpyNotebookCodeBorder" } },
    virt_text_pos = "inline",
    virt_text_repeat_linebreak = true,
    hl_mode = "combine",
    priority = 0,
  })
  vim.api.nvim_buf_set_extmark(bufnr, namespace, row, #line, {
    -- Keep long source lines visible rather than overlaying a right-hand rail.
    virt_text = { { " │", "IpyNotebookCodeBorder" } },
    virt_text_pos = "eol_right_align",
    hl_mode = "combine",
    priority = 300,
  })
end

function M.foldexpr(original)
  local last = vim.b.ipynb_frontmatter_end
  if last and vim.v.lnum <= last then
    if vim.v.lnum == 1 then return ">1" end
    return vim.v.lnum == last and "<1" or 1
  end
  return vim.api.nvim_eval(original)
end

function M.foldtext(original)
  if vim.v.foldstart == 1 and vim.v.foldend == vim.b.ipynb_frontmatter_end then
    return vim.b.ipynb_metadata_label
  end
  return original ~= "" and vim.api.nvim_eval(original) or vim.fn.foldtext()
end

local function metadata_fold(bufnr, close)
  local last = vim.b[bufnr].ipynb_frontmatter_end
  if not last then return end
  if close and vim.api.nvim_get_current_buf() == bufnr and vim.api.nvim_get_mode().mode:match("^[iR]") then return end
  for _, win in ipairs(vim.fn.win_findbuf(bufnr)) do
    vim.api.nvim_win_call(win, function()
      if not vim.wo.foldenable then return end
      local method = vim.wo.foldmethod
      if method ~= "expr" and method ~= "manual" then return end
      local expression = "v:lua.require'ipynb.markdown'.foldexpr("
      if method == "expr" and vim.wo.foldexpr:sub(1, #expression) ~= expression then
        vim.wo[0][0].foldexpr = expression .. vim.fn.string(vim.wo.foldexpr) .. ")"
      elseif vim.wo.foldmethod == "manual" and vim.fn.foldlevel(1) == 0 then
        vim.cmd(("silent 1,%dfold"):format(last))
      end
      -- Keep other fold providers untouched; unsupported providers show raw metadata.
      if vim.fn.foldlevel(1) == 0 then return end
      local text = "v:lua.require'ipynb.markdown'.foldtext("
      if vim.wo.foldtext:sub(1, #text) ~= text then
        vim.wo[0][0].foldtext = text .. vim.fn.string(vim.wo.foldtext) .. ")"
      end
      if close then vim.cmd("silent! 1foldclose") else vim.cmd("silent! 1foldopen") end
    end)
  end
end

local function active_code_cell(bufnr)
  if vim.api.nvim_get_current_buf() ~= bufnr or not vim.api.nvim_get_mode().mode:match("^[iR]") then return end
  local cursor = vim.api.nvim_win_get_cursor(0)
  local ok, cell = pcall(require("ipynb.native_ui").current, bufnr, cursor[1] - 1, cursor[2])
  if ok and cell and cell.begin and cell["end"] and cell.begin[1] ~= cell["end"][1] then
    return { first = cell.begin[1] - 1, last = cell["end"][1] + 2 }
  end
  local row = cursor[1] - 1
  local first, last = vim.b[bufnr].ipynb_markdown_active_first, vim.b[bufnr].ipynb_markdown_active_last
  if type(first) == "number" and type(last) == "number" and row >= first and row < last then
    return { first = first, last = last }
  end
  local parsed, fallback = pcall(function() return require("ipynb.cells").current() end)
  if parsed then return fallback end
end

local views = {}

local function same_range(a, b)
  return a == b or a and b and a.first == b.first and a.last == b.last
end

local function move_range(range, first, last, new_last)
  if not range or range.last <= first then return end
  local delta = new_last - last
  if range.first >= last then
    range.first, range.last = range.first + delta, range.last + delta
  else
    range.first = math.min(range.first, first)
    range.last = math.max(new_last, range.last + delta)
  end
end

local function first_fence(fences, row)
  local low, high = 1, #fences + 1
  while low < high do
    local middle = math.floor((low + high) / 2)
    if fences[middle].row < row then low = middle + 1 else high = middle end
  end
  return low
end

local function view(buf)
  if views[buf] then return views[buf] end
  local state = {}
  views[buf] = state
  vim.api.nvim_buf_attach(buf, false, {
    on_detach = function() views[buf] = nil end,
    on_bytes = function(_, _, _, _, col, _, old_rows, old_col)
      state.replaced_lines = col == 0 and old_rows > 0 and old_col == 0
    end,
    on_lines = function(_, _, tick, first, last, new_last)
      local fences = state.fences
      if not fences then return end
      local lines = vim.api.nvim_buf_get_lines(buf, first, new_last, false)
      if (first == 0 and (state.metadata_start or lines[1] == "---"
        or #lines == 0 and vim.api.nvim_buf_get_lines(buf, 0, 1, false)[1] == "---"))
        or first < (state.frontmatter_end or (state.metadata_start and 2 or 0))
        or state.open_frontmatter then
        state.fences = nil
        return
      end
      local next_fence = first_fence(fences, first)
      if fences[next_fence] and fences[next_fence].row < last then
        state.fences = nil
        return
      end
      for _, line in ipairs(lines) do
        if line:sub(1, 3) == "```" then state.fences = nil; return end
      end
      if last ~= new_last then
        for i = next_fence, #fences do fences[i].row = fences[i].row + new_last - last end
        for _, range in ipairs(state.dirty) do move_range(range, first, last, new_last) end
      end
      move_range(state.active, first, last, new_last)
      move_range(state.cursor, first, last, new_last)
      -- Deleted marks can collapse onto the first surviving row (or the new EOF).
      local count = vim.api.nvim_buf_line_count(buf)
      local changed_first = math.min(first, count - 1)
      local changed_last = math.min(count, new_last + ((last > new_last or state.replaced_lines) and 1 or 0))
      local dirty = state.dirty
      dirty[#dirty + 1] = { first = changed_first, last = changed_last }
      state.tick = tick
    end,
  })
  return state
end

local function scan_layout(buf, state, lines)
  local fences, ticks, labeled = {}, nil, false
  local frontmatter = lines[1] == "---" and lines[2] == "jupyter:"
  local last
  for index, line in ipairs(lines) do
    if frontmatter and not last and index >= 3 and line == "---" then last = index end
    local opening, language = line:match("^(```+)%s*([%w_+-]+)")
    local closing = line:match("^(```+)%s*$")
    if not ticks and opening then
      ticks, labeled = opening, true
      fences[#fences + 1] = { row = index - 1, inside = true, label = language_label(language) }
    elseif closing and (not ticks or #closing >= #ticks) then
      local label = labeled and "" or nil
      if ticks then ticks = nil else ticks = closing end
      labeled = false
      fences[#fences + 1] = { row = index - 1, inside = ticks ~= nil, label = label }
    end
  end
  state.fences, state.frontmatter_end, state.open_frontmatter = fences, last, frontmatter and not last
  state.metadata_start = lines[1] == "---"
  vim.b[buf].ipynb_frontmatter_end = last
  if last then
    local kernel = vim.b[buf].ipynb_read_kernel
    vim.b[buf].ipynb_metadata_label = type(kernel) == "string" and ("Kernel: " .. kernel:gsub("[\r\n]", " ")) or "Metadata"
  end
end

local function render_rows(buf, state, first, lines, active, cursor, width, integration)
  local fences = state.fences
  local next_fence = first_fence(fences, first)
  local inside = next_fence > 1 and fences[next_fence - 1].inside
  for index, line in ipairs(lines) do
    local row = first + index - 1
    if not integration and row >= (state.frontmatter_end or 0) and not inside then
      local hashes = line:match("^(#+)%s+")
      if hashes then
        local level = math.min(#hashes, 6)
        vim.api.nvim_buf_set_extmark(buf, namespace, row, 0, {
          line_hl_group = "IpyNotebookHeading" .. level,
          priority = 90,
        })
      end

      local col, overlay, group = list_overlay(line)
      if overlay then
        vim.api.nvim_buf_set_extmark(buf, namespace, row, col, {
          virt_text = { { overlay, group } },
          virt_text_pos = "overlay",
          hl_mode = "combine",
          priority = 110,
        })
      end
    end

    local reveal = active and row >= active.first and row < active.last
    local fence = fences[next_fence]
    if fence and fence.row == row then
      local label = fence.label
      if label and not reveal and row ~= cursor then
        local opening = label ~= ""
        vim.api.nvim_buf_set_extmark(buf, namespace, row, 0, {
          virt_text = opening and border("╭─", "╮", label, width) or border("╰", "╯", "", width),
          end_col = #line,
          conceal = "",
          virt_text_pos = "overlay",
          hl_mode = opening and "combine" or nil,
          line_hl_group = "IpyNotebookCodeBlock",
          priority = 300,
        })
      end
      next_fence, inside = next_fence + 1, fence.inside
    elseif inside and not reveal then
      render_code_line(buf, row, line)
    end
  end
end

local function render(buf, force_syntax)
  if not vim.api.nvim_buf_is_loaded(buf) then return end

  local state = view(buf)
  local tick, width = vim.api.nvim_buf_get_changedtick(buf), text_width(buf)
  local active = active_code_cell(buf)
  local editing = vim.api.nvim_get_current_buf() == buf and vim.api.nvim_get_mode().mode:match("^[iR]") ~= nil
  local cursor_row = editing and vim.api.nvim_win_get_cursor(0)[1] - 1 or nil
  local cursor
  if cursor_row and (vim.api.nvim_buf_get_lines(buf, cursor_row, cursor_row + 1, false)[1] or ""):match("^%s*`+") then
    cursor = { first = cursor_row, last = cursor_row + 1 }
  end
  local integration = require("ipynb.markdown_integration").active()
  setup_syntax(buf, editing, force_syntax, integration)
  local rendered_tick = vim.b[buf].ipynb_markdown_render_tick
  local full = not rendered_tick or not state.fences or state.tick ~= tick
    or state.width ~= width or state.integration ~= integration
  if not full and rendered_tick == tick and same_range(state.active, active)
    and same_range(state.cursor, cursor) and state.editing == editing then return end
  if rendered_tick ~= tick and not vim.api.nvim_get_mode().mode:match("^[iR]") then
    pcall(require("ipynb.cells").executable, buf)
  end

  local hidden_fence = cursor and cursor.first
  if full then
    clear(buf)
    local lines = vim.api.nvim_buf_get_lines(buf, 0, -1, false)
    scan_layout(buf, state, lines)
    render_rows(buf, state, 0, lines, active, hidden_fence, width, integration)
  else
    local ranges = state.dirty
    local function add(range)
      if range then ranges[#ranges + 1] = range end
    end
    if not same_range(state.active, active) then add(state.active); add(active) end
    if not same_range(state.cursor, cursor) then add(state.cursor); add(cursor) end
    table.sort(ranges, function(a, b) return a.first < b.first end)
    local i, count = 1, vim.api.nvim_buf_line_count(buf)
    while i <= #ranges do
      local first, last = ranges[i].first, ranges[i].last
      i = i + 1
      while ranges[i] and ranges[i].first <= last do
        last = math.max(last, ranges[i].last)
        i = i + 1
      end
      if first < count and first < last then
        last = math.min(last, count)
        -- Clearing the namespace by row also deletes a rail ending on its first row.
        local finish = last == count and -1 or { last - 1, -1 }
        for _, mark in ipairs(vim.api.nvim_buf_get_extmarks(buf, namespace, { first, 0 }, finish, {})) do
          vim.api.nvim_buf_del_extmark(buf, namespace, mark[1])
        end
        local lines = vim.api.nvim_buf_get_lines(buf, first, last, false)
        render_rows(buf, state, first, lines, active, hidden_fence, width, integration)
      end
    end
  end

  state.tick, state.width, state.integration, state.editing = tick, width, integration, editing
  state.active, state.cursor, state.dirty = active, cursor, {}
  vim.b[buf].ipynb_markdown_render_tick = tick
  vim.b[buf].ipynb_markdown_width = width
  vim.b[buf].ipynb_markdown_reveal_fences = editing
  vim.b[buf].ipynb_markdown_active_cell = active and (active.first .. ":" .. active.last)
    or cursor and ("fence:" .. cursor.first) or ""
  vim.b[buf].ipynb_markdown_active_first = active and active.first or nil
  vim.b[buf].ipynb_markdown_active_last = active and active.last or nil
end

function M.enable(bufnr)
  if not vim.api.nvim_buf_is_valid(bufnr) then
    return
  end
  for _, win in ipairs(vim.fn.win_findbuf(bufnr)) do
    if not window_options[win] or window_options[win].buf ~= bufnr then
      local saved = { buf = bufnr }
      for _, option in ipairs(display_options) do saved[option] = vim.wo[win][0][option] end
      window_options[win] = saved
    end
    vim.wo[win][0].conceallevel = 3
    vim.wo[win][0].concealcursor = "nic"
  end

  if vim.b[bufnr].ipynb_markdown_enabled ~= true then
    setup_highlights()
  end
  vim.b[bufnr].ipynb_markdown_enabled = true
  require("ipynb.guides").enable(bufnr)
  render(bufnr, true)
  metadata_fold(bufnr, true)
  require("ipynb.cell_header").refresh(bufnr)
end

function M.refresh(bufnr)
  if not vim.api.nvim_buf_is_valid(bufnr) then
    return
  end

  if vim.b[bufnr].ipynb_markdown_enabled == false then
    return
  end

  local previous_cell = vim.b[bufnr].ipynb_markdown_active_cell
  render(bufnr)
  if previous_cell ~= vim.b[bufnr].ipynb_markdown_active_cell then
    require("ipynb.cell_header").refresh(bufnr)
  end
end

function M.disable(bufnr)
  if not vim.api.nvim_buf_is_valid(bufnr) then
    return
  end

  require("ipynb.guides").disable(bufnr)
  if views[bufnr] then views[bufnr].fences = nil end
  clear(bufnr)
  metadata_fold(bufnr, false)
  require("ipynb.cell_header").clear(bufnr)
  vim.b[bufnr].ipynb_markdown_enabled = false
  vim.b[bufnr].ipynb_markdown_render_tick = nil
  vim.b[bufnr].ipynb_markdown_reveal_fences = nil
  vim.b[bufnr].ipynb_markdown_active_cell = nil
  vim.b[bufnr].ipynb_markdown_active_first = nil
  vim.b[bufnr].ipynb_markdown_active_last = nil
  vim.b[bufnr].ipynb_markdown_syntax_state = nil
  for _, win in ipairs(vim.fn.win_findbuf(bufnr)) do
    restore_window(win, bufnr)
  end
  vim.api.nvim_buf_call(bufnr, function()
    for _, group in ipairs(syntax_groups) do
      if vim.fn.hlexists(group) == 1 then vim.cmd("silent! syntax clear " .. group) end
    end
  end)
end

local cursor_group = vim.api.nvim_create_augroup("ipynb-markdown-cursor", { clear = true })
vim.api.nvim_create_autocmd("WinNew", { group = cursor_group, callback = function()
  local win = vim.api.nvim_get_current_win()
  local previous = vim.fn.win_getid(vim.fn.winnr("#"))
  local saved = window_options[previous]
  if saved and saved.buf == vim.api.nvim_win_get_buf(win) then
    window_options[win] = saved
  end
end })
vim.api.nvim_create_autocmd("WinClosed", { group = cursor_group, callback = function(ev)
  window_options[tonumber(ev.match)] = nil
end })
vim.api.nvim_create_autocmd({ "CursorMovedI", "ModeChanged" }, { group = cursor_group, callback = function(ev)
  if vim.b[ev.buf].ipynb_markdown_enabled == true then M.refresh(ev.buf) end
end })

return M
