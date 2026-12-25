--- @since 26.9.1
local M = {}

local cwd = ya.sync(function() return cx.active.current.cwd end)

local function fail(s) ya.notify { title = "grepvine", content = s, timeout = 5, level = "error" } end

function M:entry(job)
	-- yazi parses `--names` into args.names = true; turn it back into flags
	local args = {}
	for k, v in pairs(job.args) do
		if type(k) == "number" then
			args[#args + 1] = tostring(v)
		elseif v then
			args[#args + 1] = v == true and "--" .. k or "--" .. k .. "=" .. tostring(v)
		end
	end

	local dir = cwd()
	if dir.spec.is_virtual then
		return fail("Only works in local folders")
	end
	-- the plain path: in yazi's own search results, the folder is a search:// URL
	dir = Url(tostring(dir.path))

	local permit = ui.hide()
	local child, err = Command("grepvine")
		:arg(args)
		:cwd(tostring(dir))
		:stdin(Command.INHERIT)
		:stdout(Command.PIPED)
		:stderr(Command.PIPED)
		:spawn()
	local output
	if child then
		output, err = child:wait_with_output()
	end
	permit:drop()

	if not output then
		return fail("Can't run grepvine: " .. tostring(err))
	elseif output.status.code == 130 then
		return -- quit without choosing
	elseif not output.status.success then
		return fail(output.stderr)
	end

	local url = dir:join((output.stdout:gsub("\n$", "")))
	local cha = fs.cha(url)
	ya.emit(cha and cha.is_dir and "cd" or "reveal", { url, raw = true })
end

return M
