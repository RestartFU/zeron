-- Settings → Devices → Servers: a remote server is added with its address and the
-- one-time code (a wrong code says so and adds nothing), an address outside
-- private networks is warned about, a server is chosen and removed, and
-- the host is asked for each. On the shell in ui/shell_fixture.luau with
-- Settings' calls answered by ui/settings_stub.luau.

local PAGE = "#settings-page"
local NAV = "#settings-nav"

local function open(): any
	local app = mount("shell_fixture.luau")
	app:resize(1200, 900)
	app:frames(30)
	app:command("settings_stub.sign_in")
	app:command("shell.settings")
	app:frames(20)
	app:click(`{NAV} >> role:tab "Devices"`)
	app:frames(30)
	return app
end

local function asked(app: any, entry: string): boolean
	for _, c in (app:state("settings_stub_calls") :: any) or {} do
		if c == entry then
			return true
		end
	end
	return false
end

local function pair(app: any, address: string, code: string)
	app:fill(`{PAGE} >> role:textbox "Address"`, address)
	app:fill(`{PAGE} >> role:textbox "Pairing code"`, code)
	app:click(`{PAGE} >> role:button "Add server"`)
	app:frames(20)
end

test("Servers: a wrong code adds nothing and says why", function()
	local app = open()
	pair(app, "100.64.0.5:27655", "WRONG")
	expect(app:has(`{PAGE} >> "Couldn't add the server"`)).to_be(true)
	expect(app:has(`{PAGE} >> "ws://100.64.0.5:27655"`)).to_be(false)
	expect(app:error()).to_be_nil()
end)

test("Servers: a good code adds the server, and removing it asks the host", function()
	local app = open()
	pair(app, "100.64.0.5:27655", "GOODCODE")
	expect(app:has(`{PAGE} >> "ws://100.64.0.5:27655"`)).to_be(true)
	expect(app:has(`{PAGE} >> "This connection isn't encrypted"`)).to_be(false)
	app:click(`{PAGE} >> role:button "Remove"`)
	app:frames(20)
	expect(asked(app, "servers.remove:dev1")).to_be(true)
	expect(app:has(`{PAGE} >> "ws://100.64.0.5:27655"`)).to_be(false)
	expect(app:error()).to_be_nil()
end)

test("Servers: an address outside private networks is warned about", function()
	local app = open()
	pair(app, "8.8.8.8:27655", "GOODCODE")
	expect(app:has(`{PAGE} >> "This connection isn't encrypted"`)).to_be(true)
	expect(app:error()).to_be_nil()
end)

test("Servers: choosing a server asks the host to switch to it", function()
	local app = open()
	pair(app, "100.64.0.5:27655", "GOODCODE")
	app:click(`{PAGE} >> role:button "Use"`)
	app:frames(10)
	expect(asked(app, "servers.select:dev1")).to_be(true)
	expect(asked(app, "app.relaunch")).to_be(true)
	expect(app:error()).to_be_nil()
end)
