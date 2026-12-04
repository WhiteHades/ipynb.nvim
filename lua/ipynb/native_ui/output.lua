-- Virtual output, floating windows, and their visibility/focus lifecycle.
return function(state, rich)
  local M = {}
  local valid_buf, valid_win, number = state.valid_buf, state.valid_win, state.number
  local current_positions, source_window = state.current_positions, state.source_window
  local output_ns = state.output_ns
  local mouse_maps = {}
  local function mapped_lhs(buf, plug)
    local shadowed = {}
    for _, maps in ipairs({ vim.api.nvim_buf_get_keymap(buf, "n"), vim.api.nvim_get_keymap("n") }) do
      for _, map in ipairs(maps) do
        if not shadowed[map.lhs] then
          shadowed[map.lhs] = true
          if map.rhs == plug then return map.lhs end
        end
      end
    end
  end

  local function output_toggle_hint(buf, context)
    if context and context.output_toggle_hint then return context.output_toggle_hint end
    local lhs = mapped_lhs(buf, "<Plug>(ipynb-toggle-output)")
    local hint = lhs and vim.fn.keytrans(lhs) or ":IpynbToggleOutput"
    if context then context.output_toggle_hint = hint end
    return hint
  end

  local function active_mouse_map(buf, mode)
    local map = vim.api.nvim_buf_call(buf, function() return vim.fn.maparg("<LeftMouse>", mode, false, true) end)
    return next(map) and map or nil
  end

  local function clicked_output(buf, mouse)
    if not mouse then return end
    local buffer = state.buffers[buf]
    if not buffer then return end
    for _, cell in ipairs(buffer.order) do
      local target = cell.ui.mouse_more
      if target and valid_win(target.win) and cell.ui.virt_mark and target.win == mouse.winid then
        local mark = vim.api.nvim_buf_get_extmark_by_id(buf, output_ns, cell.ui.virt_mark, { details = true })
        if #mark > 0 then
          local text = vim.api.nvim_buf_get_lines(buf, mark[1], mark[1] + 1, false)[1] or ""
          local pos = vim.fn.screenpos(target.win, mark[1] + 1, math.max(1, #text))
          local row
          if pos.row > 0 then
            row = pos.row
          else
            local info = vim.fn.getwininfo(target.win)[1]
            if info and mark[1] == info.topline - 2 then
              local top = vim.fn.screenpos(target.win, info.topline, 0)
              row = info.winrow - #((mark[3] and mark[3].virt_lines) or {}) + top.row - info.winrow - 1
            end
          end
          if row and mouse.screenrow == row + target.row then return cell end
        end
      end
    end
  end

  local function install_mouse(buf)
    local maps = mouse_maps[buf] or {}
    mouse_maps[buf] = maps
    for _, mode in ipairs({ "n", "i" }) do
      local existing = active_mouse_map(buf, mode)
      local map = maps[mode] or {}
      if existing and existing.callback ~= map.handler then map.fallback = existing end
      map.handler = function()
        local ok, mouse = pcall(vim.fn.getmousepos)
        local cell = ok and clicked_output(buf, mouse)
        if cell then
          vim.schedule(function() vim.cmd.stopinsert(); M.open(cell.id) end)
          return "<Ignore>"
        end
        local fallback = map.fallback
        if not fallback then return "<LeftMouse>" end
        if fallback.callback then return fallback.callback() end
        if fallback.expr == 1 or fallback.expr == true then
          local ok, result = pcall(vim.api.nvim_eval, fallback.rhs)
          if ok then return vim.api.nvim_replace_termcodes(tostring(result or ""), true, false, true) end
        end
        return vim.api.nvim_replace_termcodes(fallback.rhs or "<LeftMouse>", true, false, true)
      end
      maps[mode] = map
      vim.keymap.set(mode, "<LeftMouse>", map.handler, {
        buffer = buf, expr = true, silent = true, desc = "Open full notebook output",
      })
    end
  end

  local function output_end(cell)
    local first, last = current_positions(cell)
    if not first or not last then return end
    local buffer = state.buffers[cell.buf]
    local tick = vim.api.nvim_buf_get_changedtick(cell.buf)
    local spans
    if vim.b[cell.buf].ipynb_code_spans_tick == tick then
      if not buffer.layout_known_spans or buffer.layout_known_tick ~= tick then
        buffer.layout_known_tick = tick
        buffer.layout_known_spans = vim.b[cell.buf].ipynb_code_spans
      end
      spans = buffer.layout_known_spans
    else
      if buffer.layout_tick ~= tick then
        buffer.layout_tick = tick
        local ok, parsed = pcall(require("ipynb.cells").spans, cell.buf)
        buffer.layout_spans = ok and parsed or nil
      end
      spans = buffer.layout_spans
    end
    if spans then
      local low, high = 1, #spans
      while low <= high do
        local middle = math.floor((low + high) / 2)
        if spans[middle].begin[1] <= first.line then low = middle + 1 else high = middle - 1 end
      end
      local span = spans[high]
      if span and last.line <= span["end"][1] then
        return { line = span["end"][1], col = span["end"][2] }
      end
    end
    return last
  end

  function M.clear_virtual(cell)
    rich.clear_images(cell, "virt")
    if cell.ui.virt_mark and valid_buf(cell.buf) then
      pcall(vim.api.nvim_buf_del_extmark, cell.buf, output_ns, cell.ui.virt_mark)
    end
    cell.ui.virt_mark = nil
    cell.ui.virt_key = nil
    cell.ui.virt_lines = nil
    cell.ui.virt_more = nil
    cell.ui.mouse_more = nil
  end

  function M.close_float(cell, restore_source)
    rich.clear_images(cell, "float")
    local float = cell.ui.float
    if not float then return false end
    local was_current = valid_win(float.win) and vim.api.nvim_get_current_win() == float.win
    if valid_win(float.win) then
      cell.ui.float_view = vim.api.nvim_win_call(float.win, vim.fn.winsaveview)
    end
    if valid_win(float.win) then pcall(vim.api.nvim_win_close, float.win, true) end
    if valid_buf(float.buf) then pcall(vim.api.nvim_buf_delete, float.buf, { force = true }) end
    if cell.ui.reserve_mark and valid_buf(cell.buf) then
      pcall(vim.api.nvim_buf_del_extmark, cell.buf, output_ns, cell.ui.reserve_mark)
    end
    cell.ui.reserve_mark = nil
    cell.ui.float = nil
    cell.ui.float_key = nil
    if restore_source and was_current and valid_win(float.source_win) then
      pcall(vim.api.nvim_set_current_win, float.source_win)
    end
    return true
  end

  local function border_size(border)
    if type(border) == "string" then
      if border == "rounded" or border == "single" or border == "double" or border == "solid" then return 2, 2 end
      if border == "shadow" then return 1, 1 end
      return 0, 0
    end
    if type(border) ~= "table" or #border == 0 then return 0, 0 end
    local function present(index)
      local item = border[((index - 1) % #border) + 1]
      if type(item) == "table" then item = item[1] end
      return type(item) == "string" and vim.fn.strdisplaywidth(item) > 0 and 1 or 0
    end
    return present(8) + present(4), present(2) + present(6)
  end

  local function cover_offset(buf, anchor)
    if not state.options.cover_empty_lines then return 0 end
    local offset, line = 0, anchor.line
    while line > 0 do
      local text = vim.api.nvim_buf_get_lines(buf, line, line + 1, false)[1] or ""
      local covered = text == ""
      for _, prefix in ipairs(state.options.cover_lines_starting_with or {}) do
        if vim.startswith(text, prefix) then covered = true break end
      end
      if not covered then return offset end
      line, offset = line - 1, offset - 1
    end
    return 0
  end

  -- Later cells reuse the window size while nothing has resized the window.
  local function remember_geometry(context, cell, win, info, api, layout)
    local after_win = source_window(cell.buf)
    local after = valid_win(after_win) and vim.fn.getwininfo(after_win)[1]
    if after_win == win and after and after.width == info.width
      and after.textoff == info.textoff and after.height == info.height then
      context.geometry = { win = win, info = info, api = api, layout = layout }
    end
  end

  function M.show_virtual(cell, force, context)
    if not state.options.virt_text_output or cell.ui.hidden or cell.data.deleted or (cell.ui.float and valid_win(cell.ui.float.win)) then
      if context then context.geometry = nil end
      M.clear_virtual(cell)
      return
    end
    local end_pos = output_end(cell)
    if not end_pos then return end
    local geometry = context and context.geometry
    if geometry and not valid_win(geometry.win) then
      context.geometry, geometry = nil, nil
    end
    local win = geometry and geometry.win or source_window(cell.buf)
    if not valid_win(win) then return end
    local info = geometry and geometry.info or vim.fn.getwininfo(win)[1]
    if not info then return end
    local width = info.width - info.textoff
    if width < 1 then
      if context then context.geometry = nil end
      M.clear_virtual(cell)
      return
    end
    local anchor = { line = end_pos.line + cover_offset(cell.buf, end_pos), col = 0 }
    local count = vim.api.nvim_buf_line_count(cell.buf)
    if state.options.virt_lines_off_by_1 and anchor.line < count - 1 then anchor.line = anchor.line + 1 end
    anchor.line = math.max(0, math.min(anchor.line, math.max(0, count - 1)))
    local api = geometry and geometry.api or rich.provider()
    local layout = geometry and geometry.layout or vim.inspect(api.layout_key and api.layout_key() or {})
    -- Virtual lines move with the text; only placed images depend on the row.
    local placed = type(cell.data.images) == "table" and #cell.data.images > 0
    local key = table.concat({ cell.revision, state.config_revision, win, placed and anchor.line or "", width,
      info.height, layout, cell.ui.expanded and 1 or 0 }, ":")
    local toggle_hint = cell.ui.virt_more and output_toggle_hint(cell.buf, context) or nil
    local cache_key = key .. ":" .. (toggle_hint or "")
    if not force and cell.ui.virt_mark and cell.ui.virt_key == cache_key then
      local mark = vim.api.nvim_buf_get_extmark_by_id(cell.buf, output_ns, cell.ui.virt_mark, {})
      if mark[1] ~= anchor.line and cell.ui.virt_lines then
        vim.api.nvim_buf_set_extmark(cell.buf, output_ns, anchor.line, 0,
          { id = cell.ui.virt_mark, virt_lines = cell.ui.virt_lines, strict = false })
      end
      if context and not geometry then remember_geometry(context, cell, win, info, api, layout) end
      return
    end
    -- Provider rendering may process resize or focus events before the next cell.
    if context and not rich.inert(api) then context.geometry = nil end
    local shape = {
      row = anchor.line,
      padding_top = 1,
      width = width,
      height = info.height,
      expanded = cell.ui.expanded,
      output_toggle_hint = function() return output_toggle_hint(cell.buf, context) end,
    }
    local lines, _, more_rows = rich.render_body(cell, shape, cell.buf, win, true)
    cell.ui.mouse_more = nil
    cell.ui.virt_more = false
    if more_rows and more_rows[1] then
      cell.ui.virt_more = true
      toggle_hint = context and context.output_toggle_hint or output_toggle_hint(cell.buf, context)
      cell.ui.mouse_more = { win = win, row = more_rows[1] }
    end
    local virt_lines = { { { string.rep(" ", width), "Normal" } } }
    for index, line in ipairs(lines) do
      local group = (index == 1 or index == #lines) and rich.border_group(cell) or "IpynbVirtualText"
      virt_lines[#virt_lines + 1] = line:match("^│.*│$")
        and { { "│", rich.border_group(cell) }, { line:sub(4, -4), group }, { "│", rich.border_group(cell) } }
        or { { line, group } }
    end
    if cell.ui.mouse_more then cell.ui.mouse_more.row = cell.ui.mouse_more.row + 1 end
    local mark_options = { virt_lines = virt_lines, strict = false }
    if cell.ui.virt_mark then mark_options.id = cell.ui.virt_mark end
    cell.ui.virt_mark = vim.api.nvim_buf_set_extmark(cell.buf, output_ns, anchor.line, 0, mark_options)
    cell.ui.virt_lines = virt_lines
    cell.ui.virt_key = key .. ":" .. (toggle_hint or "")
    for _, record in ipairs(rich.image_records(cell, "virt")) do pcall(record.api.render, record.id) end
    if #rich.image_records(cell, "virt") > 0 then rich.image_canvas(win, true) end
    if api.refresh then pcall(api.refresh) end
    if cell.ui.mouse_more then install_mouse(cell.buf) end
    if context and not context.geometry and #rich.image_records(cell, "virt") == 0 then
      remember_geometry(context, cell, win, info, api, layout)
    end
  end

  local function source_relative_row(win, row)
    local info = vim.fn.getwininfo(win)[1]
    if not info then return end
    local count = vim.api.nvim_buf_line_count(vim.api.nvim_win_get_buf(win))
    local pos = vim.fn.screenpos(win, math.min(count, row + 1), 1)
    if not pos or pos.row == 0 then return end
    return math.max(0, pos.row - info.winrow)
  end

  local function output_row(source, end_pos, info, border_height, reveal)
    local anchor_row = source_relative_row(source, end_pos.line)
    local row = anchor_row and anchor_row + 2 or info.height
    local minimum_height = math.min(3, number(state.options.output_win_max_height, 999999))
    if reveal and row + border_height + minimum_height > info.height and info.height > border_height + 2 then
      vim.api.nvim_win_call(source, function()
        vim.api.nvim_win_set_cursor(source, { end_pos.line + 1, 0 })
        vim.cmd("normal! zt")
      end)
      anchor_row = source_relative_row(source, end_pos.line)
      row = anchor_row and anchor_row + 2 or info.height
    end
    return row
  end

  local function set_float_options(win)
    local values = {
      wrap = false,
      number = false,
      relativenumber = false,
      list = false,
      signcolumn = "no",
      foldcolumn = "0",
      foldenable = false,
      winbar = "",
      colorcolumn = "",
      statuscolumn = "",
      winblend = 0,
      cursorline = false,
      winhighlight = "Normal:IpynbOutputWin,NormalNC:IpynbOutputWinNC",
    }
    for name, value in pairs(values) do
      pcall(vim.api.nvim_set_option_value, name, value, { scope = "local", win = win })
    end
  end

  local function reserve_float_space(cell, height)
    if not state.options.output_virt_lines and not state.options.cover_empty_lines then return end
    local end_pos = output_end(cell)
    if not end_pos then return end
    local row = end_pos.line + cover_offset(cell.buf, end_pos)
    if state.options.virt_lines_off_by_1 then row, height = row + 1, height - 1 end
    row = math.max(0, math.min(row, math.max(0, vim.api.nvim_buf_line_count(cell.buf) - 1)))
    local virtual = {}
    for _ = 1, math.max(0, height) do virtual[#virtual + 1] = { { "", "Normal" } } end
    local mark_options = { virt_lines = virtual, strict = false }
    if cell.ui.reserve_mark then mark_options.id = cell.ui.reserve_mark end
    cell.ui.reserve_mark = vim.api.nvim_buf_set_extmark(cell.buf, output_ns, row, 0, mark_options)
  end

  function M.render_float(cell, focus, reveal)
    local end_pos = output_end(cell)
    if not end_pos then return false end
    local float = cell.ui.float
    local source = float and float.source_win or source_window(cell.buf)
    if not valid_win(source) or vim.api.nvim_win_get_buf(source) ~= cell.buf then return false end
    local info = vim.fn.getwininfo(source)[1]
    if not info then return false end
    if float and valid_win(float.win) and cell.ui.expanded and state.options.virt_text_output
      and not focus and vim.api.nvim_get_current_win() == source then
      M.leave(cell)
      return true
    end

    local border = rich.border_with_highlight(vim.deepcopy(state.options.output_win_border), cell)
    local border_width, border_height = border_size(border)
    local row = output_row(source, end_pos, info, border_height, reveal)
    local screen_height = info.height - row - border_height
    local available_height = math.min(screen_height, number(state.options.output_win_max_height, 999999))
    local available_width = math.min(info.width - border_width, number(state.options.output_win_max_width, 999999))
    local gutter = state.options.output_win_cover_gutter and 0 or info.textoff
    available_width = available_width - gutter
    if available_width < 1 or available_height < 1 then
      if float and valid_win(float.win) and available_width > 0 and info.height > border_height + 2
        and number(state.options.output_win_max_height, 999999) > 0 then
        rich.clear_images(cell, "float")
        vim.api.nvim_win_set_config(float.win, { hide = true })
        cell.ui.float_key = nil
        return false
      end
      M.close_float(cell, true)
      M.show_virtual(cell, true)
      return false
    end

    local api = rich.provider()
    local layout = api.layout_key and api.layout_key() or {}
    local float_key = table.concat({
      cell.revision, state.config_revision, source, end_pos.line, end_pos.col,
      info.width, info.height, info.topline, vim.inspect(layout),
    }, ":")
    if float and valid_win(float.win) and cell.ui.float_key == float_key then
      if focus then vim.cmd(("noautocmd call nvim_set_current_win(%d)"):format(float.win)) end
      return true
    end

    local display_buf = float and float.buf
    local previous_view = not (float and valid_win(float.win)) and cell.ui.float_view
    local previous_cursor
    local was_at_bottom = false
    if float and valid_win(float.win) and valid_buf(display_buf) then
      previous_cursor = vim.api.nvim_win_get_cursor(float.win)
      was_at_bottom = previous_cursor[1] == vim.api.nvim_buf_line_count(display_buf)
    end
    if not valid_buf(display_buf) then
      display_buf = vim.api.nvim_create_buf(false, true)
      vim.bo[display_buf].bufhidden = "wipe"
      vim.bo[display_buf].filetype = "ipynb_output"
    end

    M.clear_virtual(cell)
    local lines = rich.render_body(cell, {
      row = 0,
      width = available_width,
      height = available_height,
    }, display_buf, float and float.win or nil, false)
    vim.api.nvim_buf_set_lines(display_buf, 0, -1, false, lines)
    vim.api.nvim_buf_clear_namespace(display_buf, output_ns, 0, -1)
    vim.api.nvim_buf_set_extmark(display_buf, output_ns, 0, 0, {
      end_col = #lines[1], hl_group = rich.border_group(cell),
    })

    local height = math.min(available_height, #lines)
    local cropped = height == screen_height and #lines > height
    if cropped and state.options.output_crop_border and type(border) == "table" and #border > 0 then
      local expanded = {}
      for index = 1, 8 do expanded[index] = vim.deepcopy(border[((index - 1) % #border) + 1]) end
      local value = expanded[6]
      expanded[6] = type(value) == "table" and { "", value[2] } or ""
      border = expanded
    end

    local win_config = {
      relative = "win",
      win = source,
      row = row,
      col = gutter,
      width = available_width,
      height = height,
      border = border,
      focusable = true,
      hide = false,
      zindex = number(state.options.output_win_zindex, 50),
    }
    if state.options.output_win_style then win_config.style = state.options.output_win_style end
    if state.options.output_show_more and not cropped and #lines > height then
      win_config.footer = { { (" 󰁅 %d More Lines "):format(#lines - height), "IpynbOutputFooter" } }
      win_config.footer_pos = "left"
    end

    if float and valid_win(float.win) then
      vim.api.nvim_win_set_config(float.win, win_config)
    else
      local ok, win = pcall(vim.api.nvim_open_win, display_buf, false, win_config)
      if not ok then
        pcall(vim.api.nvim_buf_delete, display_buf, { force = true })
        state.notify("Unable to display notebook output")
        return false
      end
      float = { buf = display_buf, win = win, source_win = source }
      cell.ui.float = float
      set_float_options(win)
      local leave = function() M.leave(cell) end
      vim.keymap.set("n", "q", leave, { buffer = display_buf, silent = true, nowait = true, desc = "return to notebook" })
      vim.keymap.set("n", "<Esc>", leave,
        { buffer = display_buf, silent = true, nowait = true, desc = "return to notebook" })
    end

    local toggle_lhs = mapped_lhs(cell.buf, "<Plug>(ipynb-toggle-output)")
    if cell.ui.float_toggle_lhs and cell.ui.float_toggle_lhs ~= toggle_lhs then
      pcall(vim.keymap.del, "n", cell.ui.float_toggle_lhs, { buffer = display_buf })
    end
    if toggle_lhs and toggle_lhs ~= "q" and toggle_lhs ~= "<Esc>" then
      vim.keymap.set("n", toggle_lhs, function() M.toggle_open(cell.id) end, {
        buffer = display_buf, silent = true, nowait = true, desc = "collapse notebook output",
      })
    end
    cell.ui.float_toggle_lhs = toggle_lhs
    local hide_lhs = mapped_lhs(cell.buf, "<Plug>(ipynb-hide-output)")
    if cell.ui.float_hide_lhs and cell.ui.float_hide_lhs ~= hide_lhs then
      pcall(vim.keymap.del, "n", cell.ui.float_hide_lhs, { buffer = display_buf })
    end
    if hide_lhs then
      vim.keymap.set("n", hide_lhs, function() M.hide(true, cell.id) end, {
        buffer = display_buf, silent = true, nowait = true, desc = "close notebook output",
      })
    end
    cell.ui.float_hide_lhs = hide_lhs

    if previous_view then
      vim.api.nvim_win_call(float.win, function() vim.fn.winrestview(previous_view) end)
    elseif previous_cursor then
      local last = vim.api.nvim_buf_line_count(display_buf)
      local target = was_at_bottom and last or math.min(previous_cursor[1], last)
      pcall(vim.api.nvim_win_set_cursor, float.win, { math.max(1, target), 0 })
    elseif state.options.floating_window_focus == "bottom" then
      pcall(vim.api.nvim_win_set_cursor, float.win, { vim.api.nvim_buf_line_count(display_buf), 0 })
    else
      pcall(vim.api.nvim_win_set_cursor, float.win, { 1, 0 })
    end

    reserve_float_space(cell, #lines + border_height + 1)
    for _, record in ipairs(rich.image_records(cell, "float")) do pcall(record.api.render, record.id) end
    if api.refresh then pcall(api.refresh) end
    cell.ui.float_key = float_key
    if focus and valid_win(float.win) then
      vim.cmd(("noautocmd call nvim_set_current_win(%d)"):format(float.win))
    end
    return true
  end

  function M.open(cell_id)
    local cell = state.find_cell(cell_id)
    if not cell then return false end
    local behavior = state.options.enter_output_behavior
    local has_float = cell.ui.float and valid_win(cell.ui.float.win)
    local existed = has_float or cell.ui.expanded
    if not existed and behavior == "no_open" then return false end
    cell.ui.hidden = false
    cell.ui.expanded = true
    if not has_float then
      local buffer = state.buffers[cell.buf]
      for _, candidate in ipairs(buffer and buffer.order or {}) do
        if candidate.ui.float and valid_win(candidate.ui.float.win) then
          M.close_float(candidate, true)
          if not candidate.ui.hidden then M.show_virtual(candidate, true) end
        end
      end
    end
    local focus = existed or behavior == "open_and_enter"
    if not focus and state.options.virt_text_output then
      local source = source_window(cell.buf)
      local info = valid_win(source) and vim.fn.getwininfo(source)[1]
      local end_pos = output_end(cell)
      if info and end_pos then
        local _, border_height = border_size(state.options.output_win_border)
        output_row(source, end_pos, info, border_height, true)
      end
      M.show_virtual(cell, true)
      return cell.ui.virt_mark ~= nil
    end
    return M.render_float(cell, focus, true)
  end

  function M.leave(cell)
    local float = cell.ui.float
    if not float then return false end
    local source = float.source_win
    if state.options.virt_text_output then
      cell.ui.expanded = true
      M.close_float(cell, false)
      M.show_virtual(cell, true)
    end
    if valid_win(source) then vim.api.nvim_set_current_win(source) end
    return true
  end

  function M.toggle_open(cell_id)
    local cell = state.find_cell(cell_id)
    if not cell then return false end
    local already_open = (cell.ui.float and valid_win(cell.ui.float.win)) or cell.ui.expanded
    if not already_open and output_end(cell) == nil then return false end
    if not already_open and state.options.enter_output_behavior == "no_open" then
      return false
    end
    if already_open then
      cell.ui.expanded = false
      M.close_float(cell, true)
      cell.ui.float_view = nil
      if not cell.ui.hidden then M.show_virtual(cell, true) end
      return true
    end
    return M.open(cell_id)
  end

  function M.show(cell_id)
    local cell = state.find_cell(cell_id)
    if not cell then return false end
    cell.ui.hidden = false
    return M.render_float(cell, false, true)
  end

  function M.hide(explicit, cell_id, leaving_buf)
    local hidden = false
    local target = explicit and state.find_cell(cell_id) or nil
    if target then
      target.ui.hidden = true
      target.ui.expanded = false
      M.clear_virtual(target)
      hidden = true
    end
    for _, buffer in pairs(state.buffers) do
      for _, cell in ipairs(buffer.order) do
        if cell.ui.float and valid_win(cell.ui.float.win) and (not target or cell.buf == target.buf)
          and (leaving_buf == nil or cell.buf == leaving_buf) then
          hidden = M.close_float(cell, true) or hidden
          if not cell.ui.hidden then M.show_virtual(cell, true) end
        end
      end
    end
    if target then target.ui.float_view = nil end
    return hidden
  end

  function M.toggle(cell_id, all)
    local cell = state.find_cell(cell_id)
    if not cell then return false end
    local buffer = state.buffers[cell.buf]
    if all and buffer then
      local any_visible = false
      for _, candidate in ipairs(buffer.order) do
        if not candidate.ui.hidden then any_visible = true break end
      end
      for _, candidate in ipairs(buffer.order) do
        candidate.ui.hidden = any_visible
        if any_visible then M.clear_virtual(candidate) else M.show_virtual(candidate, true) end
      end
      return true
    end
    cell.ui.hidden = not cell.ui.hidden
    if cell.ui.hidden then M.clear_virtual(cell) else M.show_virtual(cell, true) end
    return true
  end

  return M
end
