local M = {}

local position_ns = vim.api.nvim_create_namespace("ipynb-native-positions")
local view_ns = vim.api.nvim_create_namespace("ipynb-native-save-views")
local output_ns = vim.api.nvim_create_namespace("ipynb-native-output")
local highlight_ns = vim.api.nvim_create_namespace("ipynb-native-highlight")
local buffers = {}

local defaults = {
  auto_open_output = false,
  cover_empty_lines = false,
  cover_lines_starting_with = {},
  enter_output_behavior = "open_and_enter",
  floating_window_focus = "top",
  image_location = "both",
  image_provider = "image.nvim",
  limit_output_chars = 1000000,
  open_cmd = nil,
  output_crop_border = true,
  output_show_exec_time = true,
  output_show_more = true,
  output_virt_lines = true,
  output_win_border = { "╭", "─", "╮", "│", "╯", "─", "╰", "│" },
  output_win_cover_gutter = false,
  output_win_hide_on_leave = false,
  output_win_max_height = 999999,
  output_win_max_width = 999999,
  output_win_style = nil,
  output_win_zindex = 50,
  split_direction = "right",
  split_size = 40,
  use_border_highlights = true,
  virt_lines_off_by_1 = true,
  virt_text_max_lines = 10002,
  virt_text_output = true,
  virt_text_truncate = "bottom",
  wrap_output = true,
}

local function valid_buf(buf)
  return type(buf) == "number" and vim.api.nvim_buf_is_valid(buf)
end

local function valid_win(win)
  return type(win) == "number" and vim.api.nvim_win_is_valid(win)
end

local function number(value, fallback)
  value = tonumber(value)
  if value == nil or value ~= value then return fallback end
  return value
end

local function normalize_position(value)
  value = type(value) == "table" and value or {}
  return {
    line = math.max(0, math.floor(number(value.line or value.lineno or value[1], 0))),
    col = math.max(0, math.floor(number(value.col or value.colno or value[2], 0))),
  }
end

local function position_before(left, right)
  return left.line < right.line or (left.line == right.line and left.col < right.col)
end

local function position_at_or_before(left, right)
  return left.line < right.line or (left.line == right.line and left.col <= right.col)
end

local function notify(message, level)
  vim.schedule(function()
    vim.notify(message, level or vim.log.levels.WARN, { title = "ipynb" })
  end)
end

local function extmark_position(buf, id)
  if not valid_buf(buf) or not id then return nil end
  local ok, result = pcall(vim.api.nvim_buf_get_extmark_by_id, buf, position_ns, id, {})
  if not ok or type(result) ~= "table" or #result < 2 then return nil end
  return { line = result[1], col = result[2] }
end

local function set_position(buf, pos, id, right_gravity)
  local opts = { strict = false, right_gravity = right_gravity }
  if id then opts.id = id end
  return vim.api.nvim_buf_set_extmark(buf, position_ns, pos.line, pos.col, opts)
end

local function source_text(buf, begin_pos, end_pos)
  if not valid_buf(buf) or not position_before(begin_pos, end_pos) then return "" end
  local count = vim.api.nvim_buf_line_count(buf)
  if count == 0 or begin_pos.line >= count then return "" end
  local last_line = math.min(end_pos.line, count - 1)
  local lines = vim.api.nvim_buf_get_lines(buf, begin_pos.line, last_line + 1, false)
  if #lines == 0 then return "" end
  local first_col = math.min(begin_pos.col, #lines[1])
  local end_col = end_pos.col
  if end_pos.line >= count or end_col < 0 then end_col = #lines[#lines] end
  end_col = math.min(end_col, #lines[#lines])
  if #lines == 1 then return lines[1]:sub(first_col + 1, end_col) end
  lines[1] = lines[1]:sub(first_col + 1)
  lines[#lines] = lines[#lines]:sub(1, end_col)
  return table.concat(lines, "\n")
end

-- A whole cell whose opening fence no longer sits above its anchor was deleted.
local function deleted(cell, begin_pos)
  if not cell.ui.end_fence then return false end
  if begin_pos.line == 0 or begin_pos.line >= vim.api.nvim_buf_line_count(cell.buf) then return true end
  local opening = vim.api.nvim_buf_get_lines(cell.buf, begin_pos.line - 1, begin_pos.line, false)[1]
  return opening:match("^```+%s*[%w_+-]+") == nil
end

local function current_positions(cell, include_deleted)
  local begin_pos = extmark_position(cell.buf, cell.ui.begin_mark)
  local end_pos = extmark_position(cell.buf, cell.ui.end_mark)
  if not begin_pos or not end_pos then return nil end
  if cell.ui.end_fence then
    -- Undo moves the anchors back before the next engine request.
    if not include_deleted and (cell.data.deleted or end_pos.line <= begin_pos.line)
      and deleted(cell, begin_pos) then return nil end
    if end_pos.line <= begin_pos.line then return begin_pos, begin_pos end
    end_pos.line = end_pos.line - 1
    end_pos.col = #(vim.api.nvim_buf_get_lines(cell.buf, end_pos.line, end_pos.line + 1, false)[1] or "")
  end
  return begin_pos, end_pos
end

local function array_position(pos)
  return { pos.line, pos.col }
end

local function public_cell(cell)
  if not cell then return nil end
  local value = vim.deepcopy(cell.data)
  local begin_pos, end_pos = current_positions(cell)
  if begin_pos and end_pos then
    value.deleted = false
    value.begin, value["end"] = array_position(begin_pos), array_position(end_pos)
    value.source = cell.ui.argument or source_text(cell.buf, begin_pos, end_pos)
  end
  return value
end

local function find_cell(id, preferred_buf)
  if type(id) == "table" and id.ui then return id end
  if type(id) == "table" then id = id.id end
  preferred_buf = preferred_buf or vim.api.nvim_get_current_buf()
  local state = buffers[preferred_buf]
  if state and id ~= nil and state.by_id[tostring(id)] then return state.by_id[tostring(id)] end
  if state and id == nil then
    local current = M.current(preferred_buf)
    return current and state.by_id[tostring(current.id)] or nil
  end
  if id == nil then
    for _, candidate in pairs(buffers) do
      for _, cell in ipairs(candidate.order) do
        if cell.ui.float and cell.ui.float.buf == preferred_buf then return cell end
      end
    end
  end
  for _, candidate in pairs(buffers) do
    local cell = id ~= nil and candidate.by_id[tostring(id)] or nil
    if cell then return cell end
  end
end

local function source_window(buf)
  if vim.api.nvim_get_current_buf() == buf then return vim.api.nvim_get_current_win() end
  local wins = vim.fn.win_findbuf(buf)
  return wins and wins[1] or nil
end

local function closes_fence(line, opening)
  local closing = line:match("^(```+)%s*$")
  return opening ~= nil and closing ~= nil and #closing >= #opening
end

local function contains_cursor(buf, position, first, last)
  if first.line == last.line and first.col == last.col
    and position.line == first.line and position.col == first.col then return true end
  if position_at_or_before(first, position) and position_before(position, last) then return true end
  local row = position.line
  if row == first.line - 1 or row == last.line + 1 then
    local line = vim.api.nvim_buf_get_lines(buf, row, row + 1, false)[1] or ""
    return (row == first.line - 1 and line:match("^```+%s*[%w_+-]+") ~= nil)
      or (row == last.line + 1 and line:match("^```+%s*$") ~= nil)
  end
  return false
end

-- Own notebook state and configuration; private renderers share this table.
local view = {
  buffers = buffers,
  options = vim.deepcopy(defaults),
  config_revision = 0,
  output_ns = output_ns,
  valid_buf = valid_buf,
  valid_win = valid_win,
  number = number,
  notify = notify,
  find_cell = find_cell,
  current_positions = current_positions,
  source_window = source_window,
}
local rich = require("ipynb.native_ui.rich")(view)
local output = require("ipynb.native_ui.output")(view, rich)

local function destroy_cell(cell)
  output.close_float(cell, false)
  output.clear_virtual(cell)
  if valid_buf(cell.buf) then
    if cell.ui.begin_mark then pcall(vim.api.nvim_buf_del_extmark, cell.buf, position_ns, cell.ui.begin_mark) end
    if cell.ui.end_mark then pcall(vim.api.nvim_buf_del_extmark, cell.buf, position_ns, cell.ui.end_mark) end
  end
end

local function track_output_edits(buf, state)
  vim.api.nvim_buf_attach(buf, false, {
    on_lines = function(_, _, tick, first, last, new_last)
      if buffers[buf] ~= state then return true end
      local edit = state.output_edit
      if edit == false then return end
      local previous_tick = edit and edit.tick or state.changedtick
      if not previous_tick or tick ~= previous_tick + 1
        or (edit and (first > edit.last or last < edit.first)) then
        state.output_edit = false
        return
      end
      state.output_edit = {
        tick = tick,
        first = edit and math.min(first, edit.first) or first,
        last = edit and math.max(new_last, edit.last + new_last - last) or new_last,
      }
    end,
    on_reload = function() state.output_edit = false end,
  })
end

local refresh_cells

local function refresh(buf, force, cursor_only, edit_refresh)
  if view.shutting_down then return end
  local state = buffers[buf]
  if not state or not valid_buf(buf) then return end
  state.layout_known_spans = nil
  pcall(vim.api.nvim_buf_clear_namespace, buf, highlight_ns, 0, -1)
  local changedtick = vim.api.nvim_buf_get_changedtick(buf)
  local positions
  if cursor_only and state.changedtick == changedtick then
    state.cursor_positions = state.cursor_positions or {}
    positions = state.cursor_positions
  else
    state.cursor_positions = nil
  end
  local selected = nil
  local win = source_window(buf)
  if valid_win(win) then
    local cursor = vim.api.nvim_win_get_cursor(win)
    local position = { line = cursor[1] - 1, col = cursor[2] }
    for _, cell in ipairs(state.order) do
      local cached = positions and positions[cell]
      local begin_pos, end_pos
      if cached then
        begin_pos, end_pos = cached[1], cached[2]
      else
        begin_pos, end_pos = current_positions(cell)
        if positions then positions[cell] = { begin_pos, end_pos } end
      end
      if begin_pos and end_pos and contains_cursor(buf, position, begin_pos, end_pos) then
        selected = cell
        break
      end
    end
  end
  local selected_id = selected and tostring(selected.id) or nil
  if state.selected_id ~= selected_id then
    if not state.selected_id and selected and view.options.auto_open_output then output.render_float(selected, false) end
    state.selected_id = selected_id
  end
  if cursor_only and state.changedtick == changedtick then
    for _, cell in ipairs(state.order) do
      if cell.ui.float and valid_win(cell.ui.float.win) then output.render_float(cell, false) end
    end
    return
  end
  local info = valid_win(win) and vim.fn.getwininfo(win)[1]
  local layout = info and table.concat({win, info.width, info.textoff, info.height, view.config_revision}, ":")
  local spans = require("ipynb.cells").cached(buf, changedtick)
  local edit = state.output_edit
  -- A cover prefix can move a block across any number of preceding rows.
  local partial = edit_refresh and not force and not view.options.cover_empty_lines
    and layout and layout == state.output_layout and spans and spans == state.output_spans
    and edit ~= false and (state.changedtick == changedtick or (edit and edit.tick == changedtick))
  local rows
  if partial and edit then
    rows = {}
    for _, mark in ipairs(vim.api.nvim_buf_get_extmarks(buf, position_ns, 0, -1, {})) do
      rows[mark[1]] = mark[2]
    end
  end
  local context = {}
  for index, cell in ipairs(state.order) do
    local presentation = cell.ui
    local first, last
    if rows then
      first, last = rows[presentation.begin_mark], rows[presentation.end_mark]
      local following = state.order[index + 1]
      local next_row = following and rows[following.ui.begin_mark]
      if last and next_row then last = math.max(last, next_row - 2) end
    end
    -- Text extmarks follow shifts outside the edited cell and the adjacent fence row.
    if not partial or not presentation.end_fence or not presentation.virt_key or presentation.virt_more
      or (type(cell.data.images) == "table" and #cell.data.images > 0)
      or (rows and (not first or not last or (first <= edit.last + 1 and last >= edit.first - 1))) then
      output.show_virtual(cell, force, context)
    end
    if cell.ui.float and valid_win(cell.ui.float.win) then output.render_float(cell, false) end
  end
  require("ipynb.cell_header").refresh(buf)
  state.output_edit, state.output_layout, state.output_spans = nil, layout, spans
  state.changedtick = changedtick
end

refresh_cells = function(buf, cells)
  if view.shutting_down or #cells == 0 then return end
  local state = buffers[buf]
  local win = source_window(buf)
  local info = valid_win(win) and vim.fn.getwininfo(win)[1]
  local layout = info and table.concat({win, info.width, info.textoff, info.height, view.config_revision}, ":")
  if layout ~= state.output_layout then return refresh(buf, false) end
  local context = {}
  for _, cell in ipairs(cells) do output.show_virtual(cell, false, context) end
  -- Drawing can resize the window, and taller output moves the floats of later cells.
  info = valid_win(win) and vim.fn.getwininfo(win)[1]
  if not info or table.concat({win, info.width, info.textoff, info.height, view.config_revision}, ":") ~= layout then
    return refresh(buf, false)
  end
  for _, cell in ipairs(state.order) do
    if cell.ui.float and valid_win(cell.ui.float.win) then output.render_float(cell, false) end
  end
  require("ipynb.cell_header").update(buf, cells)
end

function M.configure(opts)
  view.shutting_down = false
  opts = type(opts) == "table" and vim.deepcopy(opts) or {}
  if type(opts.output) == "table" then
    opts.output_win_max_height = opts.output_win_max_height or opts.output.height
    opts.output_win_max_width = opts.output_win_max_width or opts.output.width
    opts.virt_text_max_lines = opts.virt_text_max_lines or opts.output.preview_lines
    opts.output = nil
  end
  for key in pairs(defaults) do
    local global = vim.g["ipynb_" .. key]
    if global ~= nil then view.options[key] = global end
  end
  view.options = vim.tbl_deep_extend("force", view.options, opts)
  view.config_revision = view.config_revision + 1
  for buf in pairs(buffers) do refresh(buf, true) end
end

-- With `ids`, `cells` holds only changed views and `ids` lists every cell in order.
-- Also returns whether an unchanged id had no local cell, and whether saved output changed.
function M.sync(buf, cells, ids)
  if view.shutting_down then return false end
  buf = number(buf, vim.api.nvim_get_current_buf())
  if not valid_buf(buf) or type(cells) ~= "table" then return false end
  local state = buffers[buf]
  if not state then
    state = { by_id = {}, order = {} }
    buffers[buf] = state
    track_output_edits(buf, state)
  end
  local seen, order, changed_any, missing, persisted = {}, {}, false, false, false
  local updated, reordered = {}, false
  local entries = cells
  if type(ids) == "table" then
    local incoming_by_id = {}
    for _, incoming in ipairs(cells) do
      if type(incoming) == "table" and incoming.id ~= nil then incoming_by_id[tostring(incoming.id)] = incoming end
    end
    entries = {}
    for _, id in ipairs(ids) do
      local key = tostring(id)
      local incoming = incoming_by_id[key]
      if incoming then
        entries[#entries + 1] = incoming
      elseif state.by_id[key] then
        entries[#entries + 1] = key
      else
        missing = true
      end
    end
  end

  for _, incoming in ipairs(entries) do
    if type(incoming) == "string" then
      seen[incoming], order[#order + 1] = true, state.by_id[incoming]
    elseif type(incoming) == "table" and incoming.id ~= nil then
      local key = tostring(incoming.id)
      local cell = state.by_id[key]
      local normalized = vim.tbl_extend("force", incoming, { buf = buf })
      local changed = not cell or not vim.deep_equal(cell.data, normalized)
      local previous_status = cell and cell.data and cell.data.status or nil
      if not cell then
        local begin_pos = normalize_position(incoming.begin)
        local end_pos = normalize_position(incoming["end"])
        local opening = begin_pos.line > 0 and vim.api.nvim_buf_get_lines(buf, begin_pos.line - 1, begin_pos.line, false)[1] or ""
        local fence = opening:match("^(```+)%s*[%w_+-]+")
        local ending = vim.api.nvim_buf_get_lines(buf, end_pos.line, end_pos.line + 2, false)
        local empty = begin_pos.line == end_pos.line and begin_pos.col == 0 and end_pos.col == 0
          and closes_fence(ending[1] or "", fence)
        local end_fence = begin_pos.col == 0 and fence ~= nil
          and (empty or (end_pos.col == #(ending[1] or "") and closes_fence(ending[2] or "", fence)))
        -- Anchor whole cells to their closing fence so linewise paste after EOF expands them.
        if end_fence and not empty then end_pos = { line = end_pos.line + 1, col = 0 } end
        reordered = true
        cell = {
          id = incoming.id,
          buf = buf,
          revision = 0,
          ui = {
            begin_mark = set_position(buf, begin_pos, nil, false),
            end_mark = set_position(buf, end_pos, nil, true),
            end_fence = end_fence,
            hidden = false,
            images = { virt = {}, float = {} },
          },
        }
        state.by_id[key] = cell
      end
      if changed then
        local previous = cell.data
        -- Status changes on cells of a stopped kernel do not change the saved notebook.
        persisted = persisted or not normalized.old or previous ~= nil and (
          not vim.deep_equal(previous.execution_count, normalized.execution_count)
          or not vim.deep_equal(previous.segments, normalized.segments)
          or not vim.deep_equal(previous.images, normalized.images)
          or previous.html ~= normalized.html
          or previous.html_revision ~= normalized.html_revision)
        cell.data = vim.deepcopy(normalized)
      end
      if cell.ui.hidden and previous_status ~= normalized.status
        and (normalized.status == "hold" or normalized.status == "running") then
        cell.ui.hidden = false
      end
      if changed then
        changed_any = true
        updated[#updated + 1] = cell
        cell.revision = cell.revision + 1
        cell.ui.virt_key, cell.ui.float_key = nil, nil
      end
      seen[key], order[#order + 1] = true, cell
    end
  end

  for id, cell in pairs(state.by_id) do
    if not seen[id] then
      reordered = true
      destroy_cell(cell)
      state.by_id[id] = nil
      if state.selected_id == id then state.selected_id = nil end
    end
  end
  -- With the same cells and text since the last sort, the order and every other cell's view still hold.
  local tick = vim.api.nvim_buf_get_changedtick(buf)
  if not reordered and #order == #state.order and state.changedtick == tick and state.sorted_tick == tick then
    if not vim.b[buf].ipynb_read_incomplete then refresh_cells(buf, updated) end
    return true, changed_any, missing, persisted
  end
  local positions = {}
  for _, cell in ipairs(order) do
    positions[cell] = extmark_position(buf, cell.ui.begin_mark) or normalize_position(cell.data.begin)
  end
  table.sort(order, function(left, right) return position_before(positions[left], positions[right]) end)
  state.order, state.by_begin, state.sorted_tick = order, nil, tick
  state.navigation = nil
  state.header_revision = (state.header_revision or 0) + 1
  if #order == 0 then
    for _, win in ipairs(vim.fn.win_findbuf(buf)) do rich.image_canvas(win, false) end
  end
  if not vim.b[buf].ipynb_read_incomplete then refresh(buf, false) end
  return true, changed_any, missing, persisted
end

-- An Ex argument has no source range to read back on reevaluation.
function M.set_argument(buf, id, source)
  local cell = find_cell(id, buf)
  if cell then cell.ui.argument = source end
end

function M.is_preview(buf, id)
  local cell = find_cell(id, buf)
  return cell and type(cell.data.kernel) == "string" and vim.startswith(cell.data.kernel, "saved:")
end

function M.positions(buf)
  buf = number(buf, vim.api.nvim_get_current_buf())
  local state = buffers[buf]
  if not state or not valid_buf(buf) then return {} end
  local result = {}
  for _, cell in ipairs(state.order) do
    local begin_pos, end_pos = current_positions(cell, true)
    if begin_pos and deleted(cell, begin_pos) then
      result[#result + 1] = { id = cell.id, deleted = true }
    elseif begin_pos and end_pos then
      result[#result + 1] = {
        id = cell.id,
        begin = array_position(begin_pos),
        ["end"] = array_position(end_pos),
        source = cell.ui.argument or source_text(buf, begin_pos, end_pos),
      }
    end
  end
  return result
end

function M.with_positions(buf, callback)
  local tick = vim.api.nvim_buf_get_changedtick(buf)
  local before = vim.api.nvim_buf_get_lines(buf, 0, -1, false)
  local marks = vim.api.nvim_buf_get_extmarks(buf, position_ns, 0, -1, { details = true })
  local views = {}
  for _, win in ipairs(vim.fn.win_findbuf(buf)) do
    views[#views + 1] = { win = win, view = vim.api.nvim_win_call(win, vim.fn.winsaveview) }
  end
  local ok, err = xpcall(callback, debug.traceback)
  if valid_buf(buf) and vim.api.nvim_buf_get_changedtick(buf) ~= tick and (#marks > 0 or #views > 0) then
    local after = vim.api.nvim_buf_get_lines(buf, 0, -1, false)
    -- Replay minimal edits on a shadow buffer to preserve anchors and editor views.
    local shadow = vim.api.nvim_create_buf(false, true)
    vim.api.nvim_buf_set_lines(shadow, 0, -1, false, before)
    for _, mark in ipairs(marks) do
      set_position(shadow, { line = mark[2], col = mark[3] }, mark[1], mark[4].right_gravity)
    end
    for _, item in ipairs(views) do
      local view = item.view
      item.cursor = vim.api.nvim_buf_set_extmark(shadow, view_ns, view.lnum - 1, view.col, {})
      item.topline = vim.api.nvim_buf_set_extmark(shadow, view_ns, view.topline - 1, 0, {})
    end
    local changes = vim.diff(table.concat(before, "\n") .. "\n", table.concat(after, "\n") .. "\n",
      { result_type = "indices", algorithm = "histogram" })
    for index = #changes, 1, -1 do
      local change = changes[index]
      local start = change[1] - (change[2] > 0 and 1 or 0)
      local replacement = vim.list_slice(after, change[3], change[3] + change[4] - 1)
      if change[2] > 0 and #replacement > 0 then
        local first, last = before[start + 1], before[start + change[2]]
        local prefix, suffix = 0, 0
        while prefix < math.min(#first, #replacement[1])
          and first:byte(prefix + 1) == replacement[1]:byte(prefix + 1) do prefix = prefix + 1 end
        local old_limit = #last - (change[2] == 1 and prefix or 0)
        local new_limit = #replacement[#replacement] - (#replacement == 1 and prefix or 0)
        while suffix < math.min(old_limit, new_limit)
          and last:byte(#last - suffix) == replacement[#replacement]:byte(#replacement[#replacement] - suffix) do
          suffix = suffix + 1
        end
        replacement[1] = replacement[1]:sub(prefix + 1)
        replacement[#replacement] = replacement[#replacement]:sub(1, #replacement[#replacement] - suffix)
        vim.api.nvim_buf_set_text(shadow, start, prefix, start + change[2] - 1, #last - suffix, replacement)
      else
        vim.api.nvim_buf_set_lines(shadow, start, start + change[2], false, replacement)
      end
    end
    for _, mark in ipairs(vim.api.nvim_buf_get_extmarks(shadow, position_ns, 0, -1, { details = true })) do
      set_position(buf, { line = mark[2], col = mark[3] }, mark[1], mark[4].right_gravity)
    end
    local state = buffers[buf]
    if state then
      state.output_layout = nil
      state.header_revision = (state.header_revision or 0) + 1
    end
    for _, item in ipairs(views) do
      if valid_win(item.win) and vim.api.nvim_win_get_buf(item.win) == buf then
        local cursor = vim.api.nvim_buf_get_extmark_by_id(shadow, view_ns, item.cursor, {})
        local topline = vim.api.nvim_buf_get_extmark_by_id(shadow, view_ns, item.topline, {})
        local view = item.view
        if view.curswant < 2147483647 then view.curswant = view.curswant + cursor[2] - view.col end
        view.lnum, view.col, view.topline = cursor[1] + 1, cursor[2], topline[1] + 1
      end
    end
    vim.api.nvim_buf_delete(shadow, { force = true })
  end
  for _, item in ipairs(views) do
    if valid_win(item.win) and vim.api.nvim_win_get_buf(item.win) == buf then
      vim.api.nvim_win_call(item.win, function() vim.fn.winrestview(item.view) end)
    end
  end
  if not ok then error(err) end
end

function M.cells(buf)
  buf = number(buf, vim.api.nvim_get_current_buf())
  local state = buffers[buf]
  if not state then return {} end
  local positions_by_id = {}
  for _, item in ipairs(M.positions(buf)) do positions_by_id[item.id] = item end
  local result = {}
  for _, cell in ipairs(state.order) do
    local value = vim.deepcopy(cell.data)
    local position = positions_by_id[cell.id]
    if position then
      value.begin, value["end"], value.source = position.begin, position["end"], position.source
    end
    result[#result + 1] = value
  end
  return result
end

function M.header_revision(buf)
  local state = buffers[buf]
  return state and state.header_revision
end

function M.cell_header(cell)
  local first = current_positions(cell)
  return first and { row = first.line - 1, execution_count = cell.data.execution_count,
    status = cell.data.status, success = cell.data.success, old = cell.data.old, group = rich.border_group(cell) }
end

local function index_begins(state)
  if not state.by_begin then
    state.by_begin = {}
    for _, item in pairs(state.by_id) do state.by_begin[item.ui.begin_mark] = item end
  end
  return state.by_begin
end

function M.navigate(name, count)
  local buf = vim.api.nvim_get_current_buf()
  local state = buffers[buf]
  if not state or #state.order == 0 then return end
  local tick = vim.api.nvim_buf_get_changedtick(buf)
  local starts = state.navigation
  if not starts or starts.tick ~= tick then
    starts = { tick = tick }
    local by_begin = index_begins(state)
    -- Extmarks arrive in document order, including after a move or undo.
    for _, mark in ipairs(vim.api.nvim_buf_get_extmarks(buf, position_ns, 0, -1, {})) do
      local cell = by_begin[mark[1]]
      if cell then
        local pos = { line = mark[2], col = mark[3] }
        if not deleted(cell, pos) then
          starts[#starts + 1], starts.last = pos, cell
        end
      end
    end
    state.navigation = starts
  end
  if #starts == 0 then return end
  if name ~= "IpynbGoto" then
    local cursor = vim.api.nvim_win_get_cursor(0)
    local pos = { line = cursor[1] - 1, col = cursor[2] }
    local low, high = 0, #starts
    while low < high do
      local mid = math.ceil((low + high) / 2)
      if position_at_or_before(starts[mid], pos) then low = mid else high = mid - 1 end
    end
    if name == "IpynbPrev" then count = -count end
    if low == 0 and count <= 0 then low = 1 end
    if low == #starts and count < 0 then
      local _, last = current_positions(starts.last)
      if last and position_before(last, pos) then low = low + 1 end
    end
    count = low + count
  end
  local target = starts[(count - 1) % #starts + 1]
  vim.api.nvim_win_set_cursor(0, { target.line + 1, target.col })
end

-- Of the cells that start on one row, the one that starts furthest right shows that row's header.
function M.owns_header(buf, cell, row)
  local by_begin = index_begins(buffers[buf])
  local mine = extmark_position(buf, cell.ui.begin_mark)
  if not mine then return false end
  for _, mark in ipairs(vim.api.nvim_buf_get_extmarks(buf, position_ns, { row + 1, 0 }, { row + 1, -1 }, {})) do
    local other = by_begin[mark[1]]
    if other and other ~= cell and mark[3] >= mine.col and current_positions(other) then return false end
  end
  return true
end

function M.cell_headers(buf)
  local result, by_row = {}, {}
  for _, cell in ipairs(buffers[buf] and buffers[buf].order or {}) do
    local header = M.cell_header(cell)
    if header then
      result[#result + 1] = header
      by_row[header.row] = header
    end
  end
  local spans = require("ipynb.cells").cached(buf, vim.api.nvim_buf_get_changedtick(buf))
  if spans then
    result = {}
    for _, span in ipairs(spans) do
      local row = span.begin[1] - 1
      result[#result + 1] = by_row[row] or { row = row, status = "new", group = "IpyNotebookCodeLabel" }
    end
  end
  return result
end

function M.current(buf, row, col)
  buf = number(buf, vim.api.nvim_get_current_buf())
  local state = buffers[buf]
  if not state then return nil end
  if row == nil then
    local win = source_window(buf)
    if not valid_win(win) then return nil end
    local cursor = vim.api.nvim_win_get_cursor(win)
    row, col = cursor[1] - 1, cursor[2]
  else
    row, col = number(row, 0), number(col, 0)
  end
  local position = { line = row, col = col }
  for _, cell in ipairs(state.order) do
    local begin_pos, end_pos = current_positions(cell)
    if begin_pos and end_pos and contains_cursor(buf, position, begin_pos, end_pos) then
      return public_cell(cell)
    end
  end
end

function M.has_buffer(buf)
  return buffers[buf] ~= nil
end

function M.clear(buf)
  buf = number(buf, vim.api.nvim_get_current_buf())
  local state = buffers[buf]
  if not state then return false end
  require("ipynb.cell_header").clear(buf)
  for _, cell in ipairs(state.order) do destroy_cell(cell) end
  if valid_buf(buf) then
    pcall(vim.api.nvim_buf_clear_namespace, buf, position_ns, 0, -1)
    pcall(vim.api.nvim_buf_clear_namespace, buf, output_ns, 0, -1)
    pcall(vim.api.nvim_buf_clear_namespace, buf, highlight_ns, 0, -1)
  end
  for _, win in ipairs(vim.fn.win_findbuf(buf)) do rich.image_canvas(win, false) end
  buffers[buf] = nil
  return true
end

function M.shutdown()
  if view.shutting_down then return end
  rich.shutdown()
  for buf in pairs(buffers) do M.clear(buf) end
end

function M.refresh(buf, cursor_only, edit_refresh)
  if view.shutting_down then return end
  buf = number(buf, vim.api.nvim_get_current_buf())
  if buffers[buf] then
    refresh(buf, false, cursor_only, edit_refresh)
    return
  end
  for _, state in pairs(buffers) do
    for _, cell in ipairs(state.order) do
      if cell.ui.float and cell.ui.float.buf == buf and valid_win(cell.ui.float.win) then
        output.render_float(cell, false)
        return
      end
    end
  end
end

M.open = output.open
M.show = output.show
M.hide = output.hide
M.toggle = output.toggle
M.toggle_open = output.toggle_open
M.image_popup = rich.image_popup
M.open_browser = rich.open_browser
M.yank = rich.yank

return M
