aardvark.register_command("script.copy-selected", function()
    local panel = aardvark.panel("left")
    local selected = {}
    for index, entry in ipairs(panel.entries) do
        if entry.selected then
            table.insert(selected, index)
        end
    end
    if #selected == 0 and panel.cursor ~= nil then
        selected = { panel.cursor }
    end
    aardvark.start_operation("copy", "left", "right", selected)
end)

aardvark.on("operation.progress", function()
    -- Event payloads will grow compatibly; panel snapshots are always available.
    local source = aardvark.panel("left")
    aardvark.progress("Copying from " .. source.location, 0, 1)
end)
