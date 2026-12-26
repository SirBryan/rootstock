//! Which registers there are, by offset, from the register maps of the specification (sections 12.8
//! and 12.10).

use crate::{Frame, Refused, Why};

/// What an offset leads to. For the ones about interrupts, the offset inside the row says which.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    DistributorControl,
    DistributorType,
    RedistributorControl,
    RedistributorType,
    Waker,
    Implementer,
    /// The component and peripheral identification registers.
    Identity,
    Group,
    SetEnable,
    ClearEnable,
    SetPending,
    ClearPending,
    SetActive,
    ClearActive,
    Priority,
    Config,
    Route,
    /// The specification has it read as zero and ignore writes in a controller like this one.
    Zero,
    /// Part of something this controller does not have.
    Missing,
}

pub(crate) struct Row {
    pub(crate) from: u32,
    to: u32,
    pub(crate) name: &'static str,
    pub(crate) kind: Kind,
}

const fn row(from: u32, to: u32, name: &'static str, kind: Kind) -> Row {
    Row {
        from,
        to,
        name,
        kind,
    }
}

const DISTRIBUTOR: &[Row] = &[
    row(0x0000, 0x0004, "GICD_CTLR", Kind::DistributorControl),
    row(0x0004, 0x0008, "GICD_TYPER", Kind::DistributorType),
    row(0x0008, 0x000c, "GICD_IIDR", Kind::Implementer),
    row(0x000c, 0x0010, "GICD_TYPER2", Kind::Zero),
    row(0x0010, 0x0014, "GICD_STATUSR", Kind::Zero),
    row(0x0040, 0x0044, "GICD_SETSPI_NSR", Kind::Missing),
    row(0x0048, 0x004c, "GICD_CLRSPI_NSR", Kind::Missing),
    row(0x0050, 0x0054, "GICD_SETSPI_SR", Kind::Missing),
    row(0x0058, 0x005c, "GICD_CLRSPI_SR", Kind::Missing),
    row(0x0080, 0x0100, "GICD_IGROUPR", Kind::Group),
    row(0x0100, 0x0180, "GICD_ISENABLER", Kind::SetEnable),
    row(0x0180, 0x0200, "GICD_ICENABLER", Kind::ClearEnable),
    row(0x0200, 0x0280, "GICD_ISPENDR", Kind::SetPending),
    row(0x0280, 0x0300, "GICD_ICPENDR", Kind::ClearPending),
    row(0x0300, 0x0380, "GICD_ISACTIVER", Kind::SetActive),
    row(0x0380, 0x0400, "GICD_ICACTIVER", Kind::ClearActive),
    row(0x0400, 0x07fc, "GICD_IPRIORITYR", Kind::Priority),
    // Affinity routing is always on, which leaves nothing of these.
    row(0x0800, 0x0bfc, "GICD_ITARGETSR", Kind::Missing),
    row(0x0c00, 0x0d00, "GICD_ICFGR", Kind::Config),
    row(0x0d00, 0x0d80, "GICD_IGRPMODR", Kind::Zero),
    row(0x0e00, 0x0f00, "GICD_NSACR", Kind::Zero),
    row(0x0f00, 0x0f04, "GICD_SGIR", Kind::Missing),
    row(0x0f10, 0x0f20, "GICD_CPENDSGIR", Kind::Missing),
    row(0x0f20, 0x0f30, "GICD_SPENDSGIR", Kind::Missing),
    row(0x0f80, 0x1000, "GICD_INMIR", Kind::Zero),
    row(0x1000, 0x1080, "GICD_IGROUPR<n>E", Kind::Missing),
    row(0x1200, 0x1280, "GICD_ISENABLER<n>E", Kind::Missing),
    row(0x1400, 0x1480, "GICD_ICENABLER<n>E", Kind::Missing),
    row(0x1600, 0x1680, "GICD_ISPENDR<n>E", Kind::Missing),
    row(0x1800, 0x1880, "GICD_ICPENDR<n>E", Kind::Missing),
    row(0x1a00, 0x1a80, "GICD_ISACTIVER<n>E", Kind::Missing),
    row(0x1c00, 0x1c80, "GICD_ICACTIVER<n>E", Kind::Missing),
    row(0x2000, 0x2400, "GICD_IPRIORITYR<n>E", Kind::Missing),
    row(0x3000, 0x3100, "GICD_ICFGR<n>E", Kind::Missing),
    row(0x3400, 0x3480, "GICD_IGRPMODR<n>E", Kind::Missing),
    row(0x3600, 0x3700, "GICD_NSACR<n>E", Kind::Missing),
    row(0x3b00, 0x3b80, "GICD_INMIR<n>E", Kind::Missing),
    row(0x6100, 0x7fe0, "GICD_IROUTER", Kind::Route),
    row(0x8000, 0xa000, "GICD_IROUTER<n>E", Kind::Missing),
    row(0xffd0, 0x10000, "GICD_PIDR and GICD_CIDR", Kind::Identity),
];

/// Of one vCPU: RD_base, then SGI_base 64 KiB after it.
const REDISTRIBUTOR: &[Row] = &[
    row(0x0000, 0x0004, "GICR_CTLR", Kind::RedistributorControl),
    row(0x0004, 0x0008, "GICR_IIDR", Kind::Implementer),
    row(0x0008, 0x0010, "GICR_TYPER", Kind::RedistributorType),
    row(0x0010, 0x0014, "GICR_STATUSR", Kind::Zero),
    row(0x0014, 0x0018, "GICR_WAKER", Kind::Waker),
    row(0x0018, 0x001c, "GICR_MPAMIDR", Kind::Missing),
    row(0x001c, 0x0020, "GICR_PARTIDR", Kind::Missing),
    row(0x0040, 0x0048, "GICR_SETLPIR", Kind::Missing),
    row(0x0048, 0x0050, "GICR_CLRLPIR", Kind::Missing),
    row(0x0070, 0x0078, "GICR_PROPBASER", Kind::Missing),
    row(0x0078, 0x0080, "GICR_PENDBASER", Kind::Missing),
    row(0x00a0, 0x00a8, "GICR_INVLPIR", Kind::Missing),
    row(0x00b0, 0x00b8, "GICR_INVALLR", Kind::Missing),
    row(0x00c0, 0x00c4, "GICR_SYNCR", Kind::Missing),
    row(0xffd0, 0x10000, "GICR_PIDR and GICR_CIDR", Kind::Identity),
    row(0x10080, 0x10084, "GICR_IGROUPR0", Kind::Group),
    row(0x10084, 0x1008c, "GICR_IGROUPR<n>E", Kind::Missing),
    row(0x10100, 0x10104, "GICR_ISENABLER0", Kind::SetEnable),
    row(0x10104, 0x1010c, "GICR_ISENABLER<n>E", Kind::Missing),
    row(0x10180, 0x10184, "GICR_ICENABLER0", Kind::ClearEnable),
    row(0x10184, 0x1018c, "GICR_ICENABLER<n>E", Kind::Missing),
    row(0x10200, 0x10204, "GICR_ISPENDR0", Kind::SetPending),
    row(0x10204, 0x1020c, "GICR_ISPENDR<n>E", Kind::Missing),
    row(0x10280, 0x10284, "GICR_ICPENDR0", Kind::ClearPending),
    row(0x10284, 0x1028c, "GICR_ICPENDR<n>E", Kind::Missing),
    row(0x10300, 0x10304, "GICR_ISACTIVER0", Kind::SetActive),
    row(0x10304, 0x1030c, "GICR_ISACTIVER<n>E", Kind::Missing),
    row(0x10380, 0x10384, "GICR_ICACTIVER0", Kind::ClearActive),
    row(0x10384, 0x1038c, "GICR_ICACTIVER<n>E", Kind::Missing),
    row(0x10400, 0x10420, "GICR_IPRIORITYR", Kind::Priority),
    row(0x10420, 0x10460, "GICR_IPRIORITYR<n>E", Kind::Missing),
    row(0x10c00, 0x10c08, "GICR_ICFGR", Kind::Config),
    row(0x10c08, 0x10c18, "GICR_ICFGR<n>E", Kind::Missing),
    row(0x10d00, 0x10d04, "GICR_IGRPMODR0", Kind::Zero),
    row(0x10d04, 0x10d0c, "GICR_IGRPMODR<n>E", Kind::Missing),
    row(0x10e00, 0x10e04, "GICR_NSACR", Kind::Zero),
    row(0x10f80, 0x10f84, "GICR_INMIR0", Kind::Zero),
    row(0x10f84, 0x11000, "GICR_INMIR<n>E", Kind::Missing),
];

/// The register at `offset` in the distributor or in one vCPU's redistributor.
pub(crate) fn find(frame: Frame, offset: u32, size: u32) -> Result<&'static Row, Refused> {
    let rows = match frame {
        Frame::Distributor => DISTRIBUTOR,
        Frame::Redistributors => REDISTRIBUTOR,
    };
    let Some(row) = rows.iter().find(|r| (r.from..r.to).contains(&offset)) else {
        return Err(Refused {
            register: "a reserved offset",
            why: Why::Missing,
        });
    };
    // Section 12.1.3. A 64-bit register may be read and written by halves.
    let sizes: &[u32] = match row.kind {
        Kind::Missing => {
            return Err(Refused {
                register: row.name,
                why: Why::Missing,
            });
        }
        Kind::Priority => &[1, 4],
        Kind::Route | Kind::RedistributorType => &[4, 8],
        _ => &[4],
    };
    if !sizes.contains(&size) || !offset.is_multiple_of(size) {
        return Err(Refused {
            register: row.name,
            why: Why::Size,
        });
    }
    Ok(row)
}
