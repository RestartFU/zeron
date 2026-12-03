-- The remote servers this app can drive, as the host keeps them
-- (src/engine/servers.rs):
--
--   servers.now:get()        { active, remote, revoked, servers = { { id, name, url, exposed } } }
-- Settings → Servers asks the host to add (`servers.add`), remove and select
-- one (`servers.remove`, `servers.select`).

local M = {}

export type Server = { id: string, name: string, url: string, exposed: boolean }

export type Snapshot = {
	active: string?,
	remote: boolean,
	revoked: boolean,
	servers: { Server },
}

M.now = ui.shared("servers", { remote = false, revoked = false, servers = {} } :: Snapshot)

return M
