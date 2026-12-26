local t = {}
for i = 1, 2000 do t[i] = (i * 7919) % 2003 end
table.sort(t)
print(t[1], t[2000], #t)
print(string.format("%.10g %5.2f %q %x", math.pi, math.exp(1), "a\nb", 255))
local words = {}
for word in ("the quick brown fox"):gmatch("%a+") do words[#words + 1] = word:upper():reverse() end
print(table.concat(words, "-"))
local squares = coroutine.wrap(function() for i = 1, 3 do coroutine.yield(i * i) end end)
print(squares(), squares(), squares())
print(pcall(error, "x"))
print(10 // 3, -10 // 3, 10 % -3, 2 ^ 0.5, 7 / 2, 1 << 62, "10" + 5)
local function fibonacci(n) return n < 2 and n or fibonacci(n - 1) + fibonacci(n - 2) end
print(fibonacci(22))
print(#string.rep("ab", 10000), ("x"):byte(), math.maxinteger + 1 == math.mininteger)
collectgarbage()
print(math.floor(-3.5), math.fmod(-7, 3), math.tointeger(3.0))
