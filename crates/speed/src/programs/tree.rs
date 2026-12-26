//! Recursion: over numbers, and over a tree.

use crate::Room;
use crate::room::{Random, Zero};

const COUNT: usize = 30_000;

#[derive(Default)]
struct Node<'a> {
    left: Option<&'a mut Node<'a>>,
    right: Option<&'a mut Node<'a>>,
    key: u64,
    count: u32,
}
// SAFETY: numbers and `None`.
unsafe impl Zero for Node<'_> {}

#[inline(never)]
fn fibonacci(n: u64) -> u64 {
    if n < 2 {
        n
    } else {
        fibonacci(n - 1) + fibonacci(n - 2)
    }
}

#[inline(never)]
fn insert<'a>(tree: &mut Node<'a>, new: &'a mut Node<'a>) {
    let side = if new.key < tree.key {
        &mut tree.left
    } else {
        &mut tree.right
    };
    match side {
        Some(side) => insert(side, new),
        None => *side = Some(new),
    }
    let count = |side: &Option<&mut Node<'a>>| side.as_ref().map_or(0, |side| side.count);
    tree.count = 1 + count(&tree.left) + count(&tree.right);
}

#[inline(never)]
fn walk(tree: Option<&Node<'_>>, depth: u64) -> u64 {
    let Some(tree) = tree else {
        return depth;
    };
    let left = walk(tree.left.as_deref(), depth + 1).wrapping_mul(3);
    left.wrapping_add(tree.key)
        .wrapping_add(walk(tree.right.as_deref(), depth + 1))
}

pub(crate) fn run(room: &mut Room<'_>) -> u64 {
    let mut result = fibonacci(32);
    let mut random = Random(17);
    for _ in 0..4 {
        let mut nodes = room.take::<Node<'_>>(COUNT).iter_mut();
        let Some(tree) = nodes.next() else { break };
        tree.key = u64::MAX >> 21;
        for node in nodes {
            node.key = random.next() >> 20;
            node.count = 1;
            insert(tree, node);
        }
        for depth in 0..10 {
            result = result.wrapping_add(walk(Some(tree), depth));
        }
        result = result.wrapping_add(tree.count.into());
    }
    result
}
