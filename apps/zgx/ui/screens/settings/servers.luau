-- Settings → Devices → Servers: remote Zeron servers (`zeron headless --listen`) this
-- app can drive in place of the engine on this computer. A server is added
-- with its address and the one-time code `zeron pair` prints there; after
-- that the app reconnects on its own. Choosing one reloads the app onto it;
-- removing one ends its access on the server too (or says how, when the
-- server can't be reached).

local ds = require("@ds")
local toast = require("@ds/toast")
local servers = require("@account/servers")
local host = require("@app/screens/settings/host")
local search = require("@app/screens/settings/search")

local M = {}

local address = ui.state("servers_address", "")
local code = ui.state("servers_code", "")
local busy = ui.state("servers_busy", false)
local problem = ui.state("servers_problem", "")
local warned = ui.state("servers_warned", false)

local function reload()
	host.call("app.relaunch", nil)
end

local function add()
	busy:set(true)
	problem:set("")
	host.call("servers.add", { address = address:peek(), code = code:peek() }):after(function(done: any)
		busy:set(false)
		address:set("")
		code:set("")
		warned:set(done.exposed == true)
	end, function(err: any)
		busy:set(false)
		problem:set(err.message or ui.t("settings.servers.failed"):get())
	end)
end

local function select(id: string?)
	host.call("servers.select", { id = id or "" }):after(reload, function(err: any)
		toast.show { title = err.message or ui.t("settings.servers.failed"):get(), tone = "danger" }
	end)
end

local function remove(id: string)
	host.call("servers.remove", { id = id }):after(function(done: any)
		if not done.revoked then
			toast.show { title = ui.t("settings.servers.unreachable", { id = id }):get(), tone = "warning" }
		end
		if done.was_active then
			reload()
		end
	end, function(err: any)
		toast.show { title = err.message or ui.t("settings.servers.failed"):get(), tone = "danger" }
	end)
end

local function row(server: servers.Server): Node
	local function active(): boolean
		return servers.now:get().active == server.id
	end
	return ds.Settings.Row {
		label = server.name,
		description = function(): string
			if active() and servers.now:get().revoked then
				return `{server.url} · {ui.t("settings.servers.revoked"):get()}`
			end
			return server.url
		end,
		control = ui.row {
			gap = "$space.2",
			items = "center",
			ds.Button {
				function(): string
					return if active() then ui.t("settings.servers.in_use"):get() else ui.t("settings.servers.use"):get()
				end,
				tone = "secondary",
				size = "sm",
				disabled = active,
				on_click = function()
					select(server.id)
				end,
			},
			ds.Button {
				ui.t("settings.servers.remove"),
				tone = "ghost",
				size = "sm",
				on_click = function()
					remove(server.id)
				end,
			},
		},
	}
end

function M.section(): Node
	return search.anchor(
		"servers",
		ui.column {
			w_full = true,
			gap = "$space.6",
			ds.Settings.Section {
				title = ui.t("settings.servers.title"),
				description = ui.t("settings.servers.description"),
				ds.Settings.Group {
					ds.Settings.Row {
						label = ui.t("settings.servers.local"),
						description = ui.t("settings.servers.local_hint"),
						control = ds.Button {
							function(): string
								return if servers.now:get().active == nil then ui.t("settings.servers.in_use"):get() else ui.t("settings.servers.use"):get()
							end,
							tone = "secondary",
							size = "sm",
							disabled = function(): boolean
								return servers.now:get().active == nil
							end,
							on_click = function()
								select(nil)
							end,
						},
					},
				},
				ds.Settings.Each(
					ui.computed(function(): { servers.Server }
						return servers.now:get().servers
					end),
					function(server: servers.Server): Node
						return row(server)
					end,
					{
						key = function(s: servers.Server): string
							return s.id
						end,
					}
				),
			},
			ds.Settings.Section {
				title = ui.t("settings.servers.add.title"),
				ui.column {
					w_full = true,
					gap = "$space.3",
					ds.TextField {
						value = address,
						label = ui.t("settings.servers.address"),
						placeholder = "100.64.0.5:27655",
						inputmode = "url",
						w_full = true,
					},
					ds.TextField {
						value = code,
						label = ui.t("settings.servers.code"),
						hint = ui.t("settings.servers.code_hint"),
						w_full = true,
					},
					ui.show(function(): boolean
						return warned:get()
					end, ds.Callout {
						tone = "warning",
						title = ui.t("settings.servers.plain_title") :: any,
						body = ui.t("settings.servers.plain_body") :: any,
					}),
					ui.show(function(): boolean
						return problem:get() ~= ""
					end, ds.Callout {
						tone = "danger",
						title = ui.t("settings.servers.add.failed") :: any,
						body = function(): string
							return problem:get()
						end,
					}),
					ds.Button {
						ui.t("settings.servers.add.button"),
						tone = "primary",
						busy = busy,
						disabled = function(): boolean
							return address:get() == "" or code:get() == ""
						end,
						on_click = add,
					},
				},
			},
		}
	)
end

return M
