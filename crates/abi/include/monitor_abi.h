/* SPDX-License-Identifier: GPL-2.0-or-later OR LGPL-3.0-or-later */
/*
 * What the monitor and the program that starts its virtual machine share. The
 * same as crates/abi/src/lib.rs, whose comments say what each field means; a
 * test there compares the two.
 */
#ifndef MONITOR_ABI_H
#define MONITOR_ABI_H

#include <assert.h>
#include <stddef.h>
#include <stdint.h>

#define MONITOR_MAGIC 0x00726f74696e6f6dULL
#define MONITOR_VERSION 4
#define MONITOR_LOW_END 0xfec00000ULL
#define MONITOR_VECTOR 0xe0
#define MONITOR_PORT 0x5e00
#define MONITOR_MAX_CPUS 64

typedef struct MonitorImageHeader {
    uint8_t jump[8];
    uint64_t magic;
    uint32_t version;
    uint32_t reserved;
    uint64_t memory;
} MonitorImageHeader;

typedef struct MonitorSpan {
    uint64_t at;
    uint64_t len;
} MonitorSpan;

typedef struct MonitorBoot {
    uint64_t magic;
    uint32_t version;
    uint32_t cpus;
    MonitorSpan image;
    MonitorSpan heap;
    MonitorSpan cache;
    MonitorSpan shared;
    MonitorSpan ram;
    uint64_t low_base;
    uint64_t arm_entry;
    uint64_t arm_x0;
    uint64_t counter_hz;
    uint64_t tsc_hz;
    uint32_t pa_bits;
    uint32_t spis;
    uint64_t gicd;
    uint64_t gicr;
    MonitorSpan store;
    MonitorSpan firmware;
} MonitorBoot;

#define MONITOR_LOG_LEN (16384 - 448)

typedef struct MonitorShared {
    uint64_t level[16];
    uint64_t raised[16];
    uint32_t irq_cpu;
    uint32_t park;
    uint64_t registers_at;
    uint64_t registers_size;
    uint64_t save_at;
    uint64_t save_len;
    uint64_t saved;
    uint64_t plain[8][2];
    uint64_t plain_changes;
    uint64_t log_end;
    uint8_t log[MONITOR_LOG_LEN];
} MonitorShared;

typedef struct MonitorRegisters {
    uint64_t x[31];
    uint64_t sp_el0;
    uint64_t sp_el1;
    uint64_t pc;
    uint64_t pstate;
    uint32_t fpcr;
    uint32_t fpsr;
    uint64_t v[32][2];
    uint64_t tpidr_el0;
    uint64_t tpidrro_el0;
    uint64_t tpidr_el1;
    uint64_t sctlr;
    uint64_t tcr;
    uint64_t ttbr0;
    uint64_t ttbr1;
    uint64_t mair;
    uint64_t cpacr;
    uint64_t vbar;
    uint64_t esr;
    uint64_t far;
    uint64_t elr;
    uint64_t spsr;
    uint64_t par;
    uint64_t contextidr;
    uint32_t on;
    uint32_t reserved;
} MonitorRegisters;

enum MonitorCall {
    MONITOR_CALL_OFF = 1,
    MONITOR_CALL_RESET = 2,
    MONITOR_CALL_CRASH = 3,
    MONITOR_CALL_LOG = 4,
    MONITOR_CALL_PARKED = 5,
    MONITOR_CALL_READY = 6,
    MONITOR_CALL_SAVE = 7,
};

static_assert(sizeof(MonitorImageHeader) == 32, "MonitorImageHeader");
static_assert(sizeof(MonitorBoot) == 192, "MonitorBoot");
static_assert(offsetof(MonitorBoot, image) == 16, "image");
static_assert(offsetof(MonitorBoot, shared) == 64, "shared");
static_assert(offsetof(MonitorBoot, low_base) == 96, "low_base");
static_assert(offsetof(MonitorBoot, tsc_hz) == 128, "tsc_hz");
static_assert(offsetof(MonitorBoot, gicr) == 152, "gicr");
static_assert(offsetof(MonitorBoot, store) == 160, "store");
static_assert(sizeof(MonitorShared) == 16384, "MonitorShared");
static_assert(offsetof(MonitorShared, irq_cpu) == 256, "irq_cpu");
static_assert(offsetof(MonitorShared, registers_at) == 264, "registers_at");
static_assert(offsetof(MonitorShared, save_at) == 280, "save_at");
static_assert(offsetof(MonitorShared, plain) == 304, "plain");
static_assert(offsetof(MonitorShared, log) == 448, "log");
static_assert(sizeof(MonitorRegisters) == 936, "MonitorRegisters");
static_assert(offsetof(MonitorRegisters, sp_el0) == 248, "sp_el0");
static_assert(offsetof(MonitorRegisters, fpcr) == 280, "fpcr");
static_assert(offsetof(MonitorRegisters, v) == 288, "v");
static_assert(offsetof(MonitorRegisters, sctlr) == 824, "sctlr");
static_assert(offsetof(MonitorRegisters, on) == 928, "on");

#endif
