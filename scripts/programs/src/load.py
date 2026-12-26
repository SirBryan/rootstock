"""Half a second or more of what Python programs do."""
import json, random, re, sys

turns = int(sys.argv[1]) if len(sys.argv) > 1 else 3


class Node:
    __slots__ = ("left", "right", "key")

    def __init__(self, key):
        self.left = self.right = None
        self.key = key

    def insert(self, key):
        node = self
        while True:
            side = "left" if key < node.key else "right"
            after = getattr(node, side)
            if after is None:
                setattr(node, side, Node(key))
                return
            node = after


def depth(node):
    return 0 if node is None else 1 + max(depth(node.left), depth(node.right))


def queens(n, row=0, columns=0, left=0, right=0):
    if row == n:
        return 1
    count = 0
    free = ~(columns | left | right) & ((1 << n) - 1)
    while free:
        bit = free & -free
        free ^= bit
        count += queens(n, row + 1, columns | bit, (left | bit) << 1, (right | bit) >> 1)
    return count


def mandelbrot(size):
    inside = 0
    for y in range(size):
        for x in range(size):
            c = complex(3 * x / size - 2, 2 * y / size - 1)
            z = 0j
            for _ in range(40):
                z = z * z + c
                if abs(z) > 2:
                    break
            else:
                inside += 1
    return inside


for turn in range(turns):
    random.seed(turn)
    tree = Node(0.5)
    for _ in range(20000):
        tree.insert(random.random())
    records = [{"id": i, "name": f"name {i * 7919 % 1009}", "score": i / 7} for i in range(6000)]
    text = json.dumps(records)
    back = json.loads(text)
    names = {}
    for match in re.finditer(r'"name": "(name \d+)"', text):
        names[match[1]] = names.get(match[1], 0) + 1
    print(depth(tree), queens(8), mandelbrot(60), len(text), back == records, max(names.values()), len(names))
    print(sum(sorted(record["score"] for record in back)[::3]), "".join(sorted(names))[:40])
