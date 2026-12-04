local M = {}
local namespace = vim.api.nvim_create_namespace("ipynb-cell-header")
local frames = { "⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏" }
local pending = false
-- Header text by extmark id; marks move with the text, so unchanged headers stay put.
local shown = {}
local rendered = {}

function M.clear(buf)
  shown[buf] = nil
  rendered[buf] = nil
  if vim.api.nvim_buf_is_valid(buf) then vim.api.nvim_buf_clear_namespace(buf, namespace, 0, -1) end
end

function M.refresh(buf)
  if not vim.api.nvim_buf_is_valid(buf) or vim.b[buf].ipynb_markdown_enabled ~= true then return M.clear(buf) end
  local wins = vim.fn.win_findbuf(buf)
  local width
  for _, win in ipairs(wins) do
    local info = vim.fn.getwininfo(win)[1]
    local available = info.width - info.textoff
    width = width and math.min(width, available) or available
  end
  if not width or width < 20 then return M.clear(buf) end
  local ui = require("ipynb.native_ui")
  local animate = vim.g.ipynb_animations ~= false and vim.g.snacks_animate ~= false and #vim.api.nvim_list_uis() > 0
  local editing = vim.api.nvim_get_current_buf() == buf and vim.api.nvim_get_mode().mode:match("^[iR]")
  local active = editing and vim.b[buf].ipynb_markdown_active_cell
  local active_row = active and tonumber(active:match("^(%d+):"))
  local tick = vim.api.nvim_buf_get_changedtick(buf)
  local spans = require("ipynb.cells").cached(buf, tick)
  local revision = ui.header_revision(buf)
  local previous = rendered[buf]
  local edit = vim.b[buf].ipynb_code_edit
  local same_rows = previous and (previous.tick == tick
    or (edit and edit.tick == tick and previous.tick >= edit.from_tick))
  if same_rows and previous.width == width and previous.spans == spans and previous.revision == revision
    and previous.active_row == active_row and not (previous.running and (animate or previous.animate)) then
    previous.tick = tick
    return
  end
  local texts = shown[buf] or {}
  shown[buf] = texts
  local marks = {}
  for _, mark in ipairs(vim.api.nvim_buf_get_extmarks(buf, namespace, 0, -1, {})) do
    if marks[mark[2]] then
      vim.api.nvim_buf_del_extmark(buf, namespace, mark[1])
      texts[mark[1]] = nil
    else
      marks[mark[2]] = mark[1]
    end
  end
  local busy, running = false, false
  for index, cell in ipairs(ui.cell_headers(buf)) do
    running = running or cell.status == "running"
    local row = cell.row
    local fence = row >= 0 and (vim.api.nvim_buf_get_lines(buf, row, row + 1, false)[1] or "") or ""
    if row >= 0 and row ~= active_row and fence:match("^```") then
      local count = type(cell.execution_count) == "number" and tostring(cell.execution_count) or " "
      local label = cell.status == "running" and "Running" or cell.status == "hold" and "Queued"
        or cell.status == "new" and "Ready" or cell.success == false and "Failed"
        or cell.old and "Previous" or cell.status == "done" and "Done" or "Ready"
      local visible = false
      if label == "Running" and animate then
        for _, win in ipairs(wins) do if vim.fn.screenpos(win, row + 1, 1).row > 0 then visible = true; break end end
      end
      local moving = label == "Running" and animate and visible
      if moving then
        label = frames[math.floor(vim.uv.hrtime() / 120000000) % #frames + 1] .. " " .. label
      end
      local edge = " ─╮"
      local text = (" Cell %d  In[%s]  %s%s"):format(index, count, label, edge)
      if vim.api.nvim_strwidth(text) > width - 12 then text = (" %d  In[%s]%s"):format(index, count, edge) end
      if vim.api.nvim_strwidth(text) > width - 12 then text = (" %d%s"):format(index, edge) end
      busy = busy or (moving and text:find("Running", 1, true) ~= nil)
      local id, value = marks[row], text .. "\0" .. (cell.group or "")
      marks[row] = nil
      if not id or texts[id] ~= value then
        id = vim.api.nvim_buf_set_extmark(buf, namespace, row, 0, {
          id = id, virt_text = { { text, cell.group } }, virt_text_pos = "right_align", priority = 310,
        })
        texts[id] = value
      end
    end
  end
  for _, id in pairs(marks) do
    vim.api.nvim_buf_del_extmark(buf, namespace, id)
    texts[id] = nil
  end
  rendered[buf] = { tick = tick, width = width, spans = spans, revision = revision, active_row = active_row,
    animate = animate, running = running }
  if busy and not pending then
    pending = true
    vim.defer_fn(function()
      pending = false
      local seen = {}
      for _, win in ipairs(vim.api.nvim_list_wins()) do
        local displayed = vim.api.nvim_win_get_buf(win)
        if not seen[displayed] and vim.b[displayed].ipynb_markdown_enabled == true then
          seen[displayed] = true
          M.refresh(displayed)
        end
      end
    end, 120)
  end
end

return M
