local ds = require("@ds")
local toast = require("@ds/toast")
local host = require("@app/screens/settings/host")
local search = require("@app/screens/settings/search")

local M = {}

type Server = { id: string, url: string }

local now = ui.shared("servers", { servers = {} } :: { active: string?, servers: { Server } })
local address = ui.state("servers_address", "")
local code = ui.state("servers_code", "")
local busy = ui.state("servers_busy", false)
local problem = ui.state("servers_problem", "")

local function failed(err: any)
	toast.show { title = err.message or ui.t("settings.servers.failed"):get(), tone = "danger" }
end

local function add()
	busy:set(true)
	problem:set("")
	host.call("servers.add", { address = address:peek(), code = code:peek() }):after(function()
		busy:set(false)
		address:set("")
		code:set("")
	end, function(err: any)
		busy:set(false)
		problem:set(err.message or ui.t("settings.servers.failed"):get())
	end)
end

local function select(id: string?)
	host.call("servers.select", { id = id or "" }):after(function()
		host.call("app.relaunch", nil)
	end, failed)
end

local function remove(id: string)
	local was_active = now:peek().active == id
	host.call("servers.remove", { id = id }):after(function(revoked: boolean)
		if not revoked then
			toast.show { title = ui.t("settings.servers.unrevoked"):get(), tone = "warning" }
		end
		if was_active then
			host.call("app.relaunch", nil)
		end
	end, failed)
end

local function row(id: string?, label: any): Node
	local function active(): boolean
		return now:get().active == id
	end
	return ds.Settings.Row {
		label = label,
		control = ui.row {
			gap = "$space.2",
			items = "center",
			ds.Button {
				function(): string
					return ui.t(if active() then "settings.servers.in_use" else "settings.servers.use"):get()
				end,
				tone = "secondary",
				size = "sm",
				disabled = active,
				on_click = function()
					select(id)
				end,
			},
			id and ds.Button {
				ui.t("settings.servers.remove"),
				tone = "ghost",
				size = "sm",
				on_click = function()
					remove(id :: string)
				end,
			} or nil,
		},
	}
end

function M.section(): Node
	return search.anchor(
		"servers",
		ds.Settings.Section {
			title = ui.t("settings.servers.title"),
			description = ui.t("settings.servers.description"),
			ds.Settings.Group { row(nil, ui.t("settings.servers.local")) },
			ds.Settings.Each(ui.computed(function(): { Server }
				return now:get().servers
			end), function(server: Server): Node
				return row(server.id, server.url)
			end, { key = function(s: Server): string
				return s.id
			end }),
			ui.column {
				w_full = true,
				gap = "$space.3",
				ds.TextField { value = address, label = ui.t("settings.servers.address"), placeholder = "100.64.0.5:27655", inputmode = "url", w_full = true },
				ds.TextField { value = code, label = ui.t("settings.servers.code"), w_full = true },
				ds.Text { function(): string
					return problem:get()
				end, tone = "danger", wrap = true },
				ds.Button {
					ui.t("settings.servers.add"),
					tone = "primary",
					busy = busy,
					disabled = function(): boolean
						return address:get() == "" or code:get() == ""
					end,
					on_click = add,
				},
			},
		}
	)
end

return M
