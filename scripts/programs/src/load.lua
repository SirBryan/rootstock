-- Half a second or more of what Lua programs do: calls, tables, strings, floating point, closures.
local turns = tonumber(arg and arg[1]) or 6

local function fibonacci(n) return n < 2 and n or fibonacci(n - 1) + fibonacci(n - 2) end

local function sieve(limit)
	local composite, count = {}, 0
	for i = 2, limit do
		if not composite[i] then
			count = count + 1
			for j = i * i, limit, i do composite[j] = true end
		end
	end
	return count
end

local function words(count)
	local seen, order = {}, {}
	for i = 1, count do
		local word = ("w%d"):format(i * 7919 % 5003)
		if seen[word] then seen[word] = seen[word] + 1 else seen[word] = 1; order[#order + 1] = word end
	end
	table.sort(order)
	return #order, #table.concat(order, " "), select(2, table.concat(order, " "):gsub("w1", "x"))
end

local function bodies(steps)
	local x, y, vx, vy = 1.0, 0.0, 0.0, 1.0
	for _ = 1, steps do
		local r = math.sqrt(x * x + y * y)
		local a = -1 / (r * r * r)
		vx, vy = vx + a * x * 0.001, vy + a * y * 0.001
		x, y = x + vx * 0.001, y + vy * 0.001
	end
	return ("%.9f %.9f"):format(x, y)
end

local Point = {}
Point.__index = Point
Point.__add = function(a, b) return setmetatable({x = a.x + b.x, y = a.y + b.y}, Point) end
function Point:size() return self.x * self.x + self.y * self.y end

local function objects(count)
	local sum = setmetatable({x = 0, y = 0}, Point)
	for i = 1, count do sum = sum + setmetatable({x = i, y = -i}, Point) end
	return sum:size()
end

for _ = 1, turns do
	print(fibonacci(27), sieve(300000), words(60000))
	print(bodies(400000), objects(200000))
end
