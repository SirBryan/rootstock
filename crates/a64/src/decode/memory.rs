//! Loads, stores, atomics and prefetches.

use super::{bit, bits, byte, extend, reg, reg_sp, signed, vreg};
use crate::inst::{Addr, AtomicOp, Fill, Inst, Key, Order, Post, Reg, Size, TagBulkOp, V, Wb};

pub(super) fn decode(w: u32) -> Option<Inst> {
    let vector = bit(w, 26);
    match (bits(w, 29, 27), bit(w, 24)) {
        (0b001, false) if !vector => exclusive(w),
        (0b001, false) if !bit(w, 31) => multiple(w),
        (0b001, true) if vector && !bit(w, 31) => single_lane(w),
        (0b011, false) => literal(w),
        (0b011, true) if !vector && bit(w, 21) => tags(w),
        (0b011, true) if !vector => weakly_ordered(w),
        (0b101, _) => pair(w),
        (0b111, true) => {
            let off = bits(w, 21, 10) as i32;
            single(w, |size| Addr::Imm {
                rn: reg_sp(w, 5),
                wb: Wb::No,
                off: off << size.log2(),
            })
        }
        (0b111, false) => match (bit(w, 21), bits(w, 11, 10)) {
            (false, 0b10) => {
                if vector {
                    return None;
                }
                match single(w, |_| offset(w, Wb::No))? {
                    Inst::Load {
                        size,
                        fill,
                        order,
                        rt,
                        addr,
                        ..
                    } => Some(Inst::Load {
                        size,
                        fill,
                        order,
                        user: true,
                        rt,
                        addr,
                    }),
                    Inst::Store {
                        size,
                        order,
                        rt,
                        addr,
                        ..
                    } => Some(Inst::Store {
                        size,
                        order,
                        user: true,
                        rt,
                        addr,
                    }),
                    _ => None,
                }
            }
            (false, 0b00) => single(w, |_| offset(w, Wb::No)),
            (false, mode) => {
                let wb = if mode == 0b01 { Wb::Post } else { Wb::Pre };
                let inst = single(w, |_| offset(w, wb))?;
                (!matches!(inst, Inst::Prefetch { .. })).then_some(inst)
            }
            (true, 0b10) => {
                if !bit(w, 14) {
                    return None;
                }
                let ext = extend(bits(w, 15, 13));
                single(w, |size| Addr::Reg {
                    rn: reg_sp(w, 5),
                    rm: reg(w, 16),
                    ext,
                    shift: if bit(w, 12) { size.log2() as u8 } else { 0 },
                })
            }
            (true, _) if vector => None,
            (true, 0b00) => atomic(w),
            (true, mode) => {
                if bits(w, 31, 30) != 3 {
                    return None;
                }
                Some(Inst::LoadAuth {
                    key: if bit(w, 23) { Key::Db } else { Key::Da },
                    rt: reg(w, 0),
                    rn: reg_sp(w, 5),
                    wb: if mode == 0b11 { Wb::Pre } else { Wb::No },
                    off: signed(bits(w, 22, 22) << 9 | bits(w, 20, 12), 10) * 8,
                })
            }
        },
        _ => None,
    }
}

/// The base and signed 9-bit offset most forms share.
fn offset(w: u32, wb: Wb) -> Addr {
    Addr::Imm {
        rn: reg_sp(w, 5),
        wb,
        off: signed(bits(w, 20, 12), 9),
    }
}

/// A load, store or prefetch of one register, by the size and operation bits they all share.
#[inline(always)]
fn single(w: u32, addr: impl FnOnce(Size) -> Addr) -> Option<Inst> {
    let (size, opc) = (bits(w, 31, 30), bits(w, 23, 22));
    if bit(w, 26) {
        let size = match (opc & 2 != 0, size) {
            (false, _) => Size::of(size),
            (true, 0) => Size::Q,
            (true, _) => return None,
        };
        let (vt, addr) = (vreg(w, 0), addr(size));
        return Some(if opc & 1 != 0 {
            Inst::VLoad { size, vt, addr }
        } else {
            Inst::VStore { size, vt, addr }
        });
    }
    let width = Size::of(size);
    let (rt, addr) = (reg(w, 0), addr(width));
    let (order, user) = (Order::No, false);
    let fill = match (opc, size) {
        (0, _) => {
            return Some(Inst::Store {
                size: width,
                order,
                user,
                rt,
                addr,
            });
        }
        (1, _) => Fill::Zero,
        (2, 3) => {
            return Some(Inst::Prefetch {
                op: byte(w, 4, 0),
                addr,
            });
        }
        (2, _) => Fill::Sign64,
        (_, 0 | 1) => Fill::Sign32,
        _ => return None,
    };
    Some(Inst::Load {
        size: width,
        fill,
        order,
        user,
        rt,
        addr,
    })
}

fn literal(w: u32) -> Option<Inst> {
    let off = signed(bits(w, 23, 5), 19) * 4;
    let size = bits(w, 31, 30);
    if bit(w, 26) {
        let vload = Inst::VLoadLit {
            size: Size::of(size + 2),
            vt: vreg(w, 0),
            off,
        };
        return (size != 3).then_some(vload);
    }
    let rt = reg(w, 0);
    Some(match size {
        0 => Inst::LoadLit {
            size: Size::S,
            fill: Fill::Zero,
            rt,
            off,
        },
        1 => Inst::LoadLit {
            size: Size::D,
            fill: Fill::Zero,
            rt,
            off,
        },
        2 => Inst::LoadLit {
            size: Size::S,
            fill: Fill::Sign64,
            rt,
            off,
        },
        _ => Inst::PrefetchLit {
            op: byte(w, 4, 0),
            off,
        },
    })
}

/// LDAPUR and STLUR.
fn weakly_ordered(w: u32) -> Option<Inst> {
    if bits(w, 11, 10) != 0 {
        return None;
    }
    match single(w, |_| offset(w, Wb::No))? {
        Inst::Load {
            size,
            fill,
            user,
            rt,
            addr,
            ..
        } => Some(Inst::Load {
            size,
            fill,
            order: Order::Weak,
            user,
            rt,
            addr,
        }),
        Inst::Store {
            size,
            user,
            rt,
            addr,
            ..
        } => Some(Inst::Store {
            size,
            order: Order::Strong,
            user,
            rt,
            addr,
        }),
        _ => None,
    }
}

fn tags(w: u32) -> Option<Inst> {
    if bits(w, 31, 30) != 3 {
        return None;
    }
    let (opc, mode) = (bits(w, 23, 22), bits(w, 11, 10));
    let (rn, off) = (reg_sp(w, 5), signed(bits(w, 20, 12), 9) * 16);
    let wb = match mode {
        0 => {
            if opc == 1 {
                return Some(Inst::LoadTag {
                    rt: reg(w, 0),
                    rn,
                    off,
                });
            }
            let op = match opc {
                0 => TagBulkOp::Stzgm,
                2 => TagBulkOp::Stgm,
                _ => TagBulkOp::Ldgm,
            };
            return (off == 0).then_some(Inst::TagBulk {
                op,
                rt: reg(w, 0),
                rn,
            });
        }
        1 => Wb::Post,
        2 => Wb::No,
        _ => Wb::Pre,
    };
    Some(Inst::StoreTag {
        zero: opc & 1 != 0,
        pair: opc & 2 != 0,
        rt: reg_sp(w, 0),
        rn,
        wb,
        off,
    })
}

fn pair(w: u32) -> Option<Inst> {
    let (opc, load, mode) = (bits(w, 31, 30), bit(w, 22), bits(w, 24, 23));
    let nt = mode == 0;
    let wb = [Wb::No, Wb::Post, Wb::No, Wb::Pre][mode as usize];
    let (rn, imm) = (reg_sp(w, 5), signed(bits(w, 21, 15), 7));
    if opc == 3 {
        return None;
    }
    if bit(w, 26) {
        let size = Size::of(opc + 2);
        let (vt, vt2, off) = (vreg(w, 0), vreg(w, 10), imm << size.log2());
        return Some(if load {
            Inst::VLoadPair {
                size,
                nt,
                vt,
                vt2,
                rn,
                wb,
                off,
            }
        } else {
            Inst::VStorePair {
                size,
                nt,
                vt,
                vt2,
                rn,
                wb,
                off,
            }
        });
    }
    let (rt, rt2) = (reg(w, 0), reg(w, 10));
    let (size, fill) = match opc {
        0 => (Size::S, Fill::Zero),
        1 if nt => return None,
        1 if load => (Size::S, Fill::Sign64),
        1 => {
            return Some(Inst::StoreTagPair {
                rt,
                rt2,
                rn,
                wb,
                off: imm * 16,
            });
        }
        _ => (Size::D, Fill::Zero),
    };
    let off = imm << size.log2();
    Some(if load {
        Inst::LoadPair {
            size,
            fill,
            nt,
            rt,
            rt2,
            rn,
            wb,
            off,
        }
    } else {
        Inst::StorePair {
            size,
            nt,
            rt,
            rt2,
            rn,
            wb,
            off,
        }
    })
}

/// Exclusives, LDAR and STLR, and compare-and-swap.
fn exclusive(w: u32) -> Option<Inst> {
    let size = Size::of(bits(w, 31, 30));
    let (load, strong) = (bit(w, 22), bit(w, 15));
    let (rs, rt2, rn, rt) = (reg(w, 16), reg(w, 10), reg_sp(w, 5), reg(w, 0));
    Some(match (bit(w, 23), bit(w, 21)) {
        (false, false) if load => Inst::LoadEx {
            size,
            acquire: strong,
            rt,
            rn,
        },
        (false, false) => Inst::StoreEx {
            size,
            release: strong,
            rs,
            rt,
            rn,
        },
        (false, true) if size >= Size::S => {
            if load {
                Inst::LoadExPair {
                    size,
                    acquire: strong,
                    rt,
                    rt2,
                    rn,
                }
            } else {
                Inst::StoreExPair {
                    size,
                    release: strong,
                    rs,
                    rt,
                    rt2,
                    rn,
                }
            }
        }
        (false, true) => {
            if rt2 != Reg::ZR || bit(w, 16) || bit(w, 0) {
                return None;
            }
            let size = if size == Size::B { Size::S } else { Size::D };
            Inst::CasPair {
                size,
                acquire: load,
                release: strong,
                rs,
                rt,
                rn,
            }
        }
        (true, false) => {
            let order = if strong { Order::Strong } else { Order::Region };
            let addr = Addr::Imm {
                rn,
                wb: Wb::No,
                off: 0,
            };
            if load {
                Inst::Load {
                    size,
                    fill: Fill::Zero,
                    order,
                    user: false,
                    rt,
                    addr,
                }
            } else {
                Inst::Store {
                    size,
                    order,
                    user: false,
                    rt,
                    addr,
                }
            }
        }
        (true, true) => {
            if rt2 != Reg::ZR {
                return None;
            }
            Inst::Cas {
                size,
                acquire: load,
                release: strong,
                rs,
                rt,
                rn,
            }
        }
    })
}

fn atomic(w: u32) -> Option<Inst> {
    let size = Size::of(bits(w, 31, 30));
    let (acquire, release) = (bit(w, 23), bit(w, 22));
    let (rs, rn, rt) = (reg(w, 16), reg_sp(w, 5), reg(w, 0));
    let op = match (bit(w, 15), bits(w, 14, 12)) {
        (false, op) => AtomicOp::ALL[op as usize],
        (true, 0) => AtomicOp::Swp,
        (true, 4) if acquire && !release => {
            let addr = Addr::Imm {
                rn,
                wb: Wb::No,
                off: 0,
            };
            let (fill, order) = (Fill::Zero, Order::Weak);
            return Some(Inst::Load {
                size,
                fill,
                order,
                user: false,
                rt,
                addr,
            });
        }
        (true, op) if size == Size::D && !acquire && !release => {
            // Eight registers from an even one, none past x29.
            if bit(w, 0) || bits(w, 4, 3) == 3 {
                return None;
            }
            return Some(match op {
                1 if rs == Reg::ZR => Inst::Store64 { rt, rn },
                2 => Inst::Store64Status {
                    el0: true,
                    rs,
                    rt,
                    rn,
                },
                3 => Inst::Store64Status {
                    el0: false,
                    rs,
                    rt,
                    rn,
                },
                5 if rs == Reg::ZR => Inst::Load64 { rt, rn },
                _ => return None,
            });
        }
        _ => return None,
    };
    Some(Inst::Atomic {
        op,
        size,
        acquire,
        release,
        rs,
        rt,
        rn,
    })
}

/// The write-back of a vector structure access; its register field is zero where there is none.
fn post(w: u32) -> Option<Post> {
    match (bit(w, 23), bits(w, 20, 16)) {
        (false, 0) => Some(Post::No),
        (false, _) => None,
        (true, 31) => Some(Post::Bytes),
        (true, _) => Some(Post::Reg(reg(w, 16))),
    }
}

fn multiple(w: u32) -> Option<Inst> {
    let (q, esz) = (bit(w, 30), Size::of(bits(w, 11, 10)));
    let (regs, interleave) = match bits(w, 15, 12) {
        0b0000 => (4, true),
        0b0010 => (4, false),
        0b0100 => (3, true),
        0b0110 => (3, false),
        0b0111 => (1, false),
        0b1000 => (2, true),
        0b1010 => (2, false),
        _ => return None,
    };
    if bit(w, 21) || interleave && esz == Size::D && !q {
        return None;
    }
    let (vt, rn, post) = (vreg(w, 0), reg_sp(w, 5), post(w)?);
    Some(Inst::VMulti {
        load: bit(w, 22),
        esz,
        q,
        regs,
        interleave,
        vt,
        rn,
        post,
    })
}

fn single_lane(w: u32) -> Option<Inst> {
    let (q, load, s, size) = (bit(w, 30), bit(w, 22), byte(w, 12, 12), byte(w, 11, 10));
    let regs = (byte(w, 13, 13) << 1 | byte(w, 21, 21)) + 1;
    let (vt, rn, post): (V, Reg, Post) = (vreg(w, 0), reg_sp(w, 5), post(w)?);
    let top = byte(w, 30, 30);
    let (esz, lane) = match (bits(w, 15, 14), size) {
        (0, _) => (Size::B, top << 3 | s << 2 | size),
        (1, 0 | 2) => (Size::H, top << 2 | s << 1 | size >> 1),
        (2, 0) => (Size::S, top << 1 | s),
        (2, 1) if s == 0 => (Size::D, top),
        (3, _) if load && s == 0 => {
            return Some(Inst::VLoadDup {
                esz: Size::of(u32::from(size)),
                q,
                regs,
                vt,
                rn,
                post,
            });
        }
        _ => return None,
    };
    Some(Inst::VLane {
        load,
        esz,
        lane,
        regs,
        vt,
        rn,
        post,
    })
}
