-- Configure a named JSON feed "lights" with {room: {available: true}}.
-- Configure the optional named image "floorplan". No endpoint URLs go in Lua.
local rooms = {
    {"bedroom-light", "Pieza"},
    {"kitchen-light", "Cocina"},
    {"closet-light", "Vestidor"},
    {"bathroom-light", "Baño"},
}
return {
    name = "House Control",
    size = {2, 2},
    refresh = 60,
    render = function(ctx)
        local lights = ctx.feeds.lights or {}
        local lines = {}
        for _, room in ipairs(rooms) do
            local state = lights[room[1]]
            local available = type(state) == "table" and state.available == true
            table.insert(lines, ui.actionRow(room[1], {
                label = available and room[2] or (room[2] .. " · Offline"),
                disabled = not available,
                width = 165,
            }))
        end
        table.insert(lines, ui.row {
            top = 8, left = 185,
            ui.image("floorplan", {width = 250, height = 235}),
        })
        return ui.column(lines)
    end,
}
