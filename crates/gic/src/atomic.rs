//! The atomics the controller is made of: core's. In the tests they are core's as well, but give the
//! test a say before each access, so that it can run several vCPUs in any order of their steps.

#[cfg(not(test))]
pub(crate) use core::sync::atomic::{AtomicU32, AtomicU64};

#[cfg(test)]
pub(crate) use tested::{AtomicU32, AtomicU64};

#[cfg(test)]
#[expect(
    unreachable_pub,
    reason = "they stand in for core's, which the crate's interface names"
)]
mod tested {
    use core::sync::atomic::{self, Ordering};

    use crate::races::step;

    macro_rules! atomic {
        ($name:ident, $value:ty) => {
            pub struct $name(atomic::$name);

            impl $name {
                pub const fn new(value: $value) -> $name {
                    $name(atomic::$name::new(value))
                }
                pub fn load(&self, order: Ordering) -> $value {
                    step();
                    self.0.load(order)
                }
                pub fn store(&self, value: $value, order: Ordering) {
                    step();
                    self.0.store(value, order);
                }
                pub fn fetch_or(&self, value: $value, order: Ordering) -> $value {
                    step();
                    self.0.fetch_or(value, order)
                }
                pub fn fetch_and(&self, value: $value, order: Ordering) -> $value {
                    step();
                    self.0.fetch_and(value, order)
                }
            }
        };
    }
    atomic!(AtomicU32, u32);
    atomic!(AtomicU64, u64);

    impl AtomicU64 {
        pub fn swap(&self, value: u64, order: Ordering) -> u64 {
            step();
            self.0.swap(value, order)
        }
        pub fn fetch_add(&self, value: u64, order: Ordering) -> u64 {
            step();
            self.0.fetch_add(value, order)
        }
        pub fn compare_exchange(
            &self,
            old: u64,
            new: u64,
            success: Ordering,
            failure: Ordering,
        ) -> Result<u64, u64> {
            step();
            self.0.compare_exchange(old, new, success, failure)
        }
        pub fn compare_exchange_weak(
            &self,
            old: u64,
            new: u64,
            success: Ordering,
            failure: Ordering,
        ) -> Result<u64, u64> {
            self.compare_exchange(old, new, success, failure)
        }
    }
}
