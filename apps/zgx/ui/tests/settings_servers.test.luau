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
	expect(app:has(`{PAGE} >> "The server refused that code: it may be wrong, expired or already used."`)).to_be(true)
	expect(app:has(`{PAGE} >> "ws://100.64.0.5:27655"`)).to_be(false)
	expect(app:error()).to_be_nil()
end)

test("Servers: a good code adds the server, and removing it asks the host", function()
	local app = open()
	pair(app, "100.64.0.5:27655", "GOODCODE")
	expect(app:has(`{PAGE} >> "ws://100.64.0.5:27655"`)).to_be(true)
	app:click(`{PAGE} >> role:button "Remove"`)
	app:frames(20)
	expect(asked(app, "servers.remove:dev1")).to_be(true)
	expect(app:has(`{PAGE} >> "ws://100.64.0.5:27655"`)).to_be(false)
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
