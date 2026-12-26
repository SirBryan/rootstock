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
#define MONITOR_VERSION 2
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
} MonitorBoot;

#define MONITOR_LOG_LEN (16384 - 312)

typedef struct MonitorShared {
    uint64_t level[16];
    uint64_t raised[16];
    uint32_t irq_cpu;
    uint32_t park;
    uint64_t state_at;
    uint64_t state_size;
    uint64_t save_at;
    uint64_t save_len;
    uint64_t saved;
    uint64_t log_end;
    uint8_t log[MONITOR_LOG_LEN];
} MonitorShared;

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
static_assert(sizeof(MonitorBoot) == 176, "MonitorBoot");
static_assert(offsetof(MonitorBoot, image) == 16, "image");
static_assert(offsetof(MonitorBoot, shared) == 64, "shared");
static_assert(offsetof(MonitorBoot, low_base) == 96, "low_base");
static_assert(offsetof(MonitorBoot, tsc_hz) == 128, "tsc_hz");
static_assert(offsetof(MonitorBoot, gicr) == 152, "gicr");
static_assert(offsetof(MonitorBoot, store) == 160, "store");
static_assert(sizeof(MonitorShared) == 16384, "MonitorShared");
static_assert(offsetof(MonitorShared, irq_cpu) == 256, "irq_cpu");
static_assert(offsetof(MonitorShared, save_at) == 280, "save_at");
static_assert(offsetof(MonitorShared, log) == 312, "log");

#endif
