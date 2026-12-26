import collections, decimal, functools, hashlib, itertools, json, math, random, re, struct

print(sum(i * i for i in range(10000)), 3**200 % 1000007, math.sin(1), math.gamma(5.5), 7.0 // 2, round(2.675, 2))
print(json.dumps({"a": [1, 2.5, None, True], "b": "\u00e9"}, sort_keys=True), json.loads('[1e10, -0.0, "x"]'))
print(re.sub(r"(\w+) (\w+)", r"\2 \1", "hello world foo bar"), re.findall(r"\d+", "a1b22c333"))
for name in ("md5", "sha1", "sha256", "sha512", "sha3_256", "blake2b"):
    print(name, hashlib.new(name, b"abc" * 1000).hexdigest())
random.seed(1)
numbers = [random.random() for _ in range(2000)]
print(sum(sorted(numbers)[:100]), random.randint(1, 10**30))
print(decimal.Decimal(1) / decimal.Decimal(7), struct.pack("<fdhq", 1.5, 2.5, -3, 1 << 40).hex())
print(collections.Counter("mississippi").most_common(2), list(itertools.permutations("abc"))[3])


@functools.lru_cache(None)
def fibonacci(n):
    return n if n < 2 else fibonacci(n - 1) + fibonacci(n - 2)


print(fibonacci(300))
print(type("X", (), {"value": property(lambda self: 42)})().value)
try:
    1 / 0
except ZeroDivisionError as error:
    print(repr(error))
print(float("nan"), float("inf"), 1e308 * 10, int(1e18), hash(3.5), (0.1).hex(), f"{math.pi:.15g}")
