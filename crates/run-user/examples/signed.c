// A static arm64 Linux program in which every pointer to code is signed, as in Apple's arm64e: calls, returns, function
// pointers and tables of them. Of pointers to data it signs those that say so. It is C, as no Rust compiler signs calls for Linux. The
// README one directory up has the commands.
//
// It needs no C library, as none is built this way by a distribution. So it begins by itself, and does what a loader would:
// it signs the pointers that its file has in its data, by the linker's list of them.
#include <ptrauth.h>
#include <stdint.h>

static long call(long number, long a, long b, long c) {
  register long x8 __asm__("x8") = number;
  register long x0 __asm__("x0") = a;
  register long x1 __asm__("x1") = b;
  register long x2 __asm__("x2") = c;
  __asm__ volatile("svc 0" : "+r"(x0) : "r"(x8), "r"(x1), "r"(x2) : "memory");
  return x0;
}

// An entry of the list: where a pointer is, and what it is to be, both from the program's start. How to sign it stands where it is.
struct entry {
  uint64_t at;
  uint64_t kind;
  uint64_t to;
};
#define HIDDEN __attribute__((visibility("hidden")))
extern const struct entry signed_data[] HIDDEN, signed_data_end[] HIDDEN;
extern char __ehdr_start[] HIDDEN;

static void sign_data(void) {
  for (const struct entry *entry = signed_data; entry < signed_data_end; entry++) {
    uint64_t *at = (uint64_t *)(__ehdr_start + entry->at);
    uint64_t how = *at, pointer = (uint64_t)__ehdr_start + entry->to, other = how >> 32 & 0xffff;
    if (how >> 63)
      other = ((uint64_t)at & 0xffffffffffff) | other << 48;
    switch (how >> 60 & 3) {
    case 0: __asm__("pacia %0, %1" : "+r"(pointer) : "r"(other)); break;
    case 1: __asm__("pacib %0, %1" : "+r"(pointer) : "r"(other)); break;
    case 2: __asm__("pacda %0, %1" : "+r"(pointer) : "r"(other)); break;
    case 3: __asm__("pacdb %0, %1" : "+r"(pointer) : "r"(other)); break;
    }
    *at = pointer;
  }
}

// Objects of two classes, whose methods are found by a signed pointer to a table of signed pointers.
struct object;
struct class {
  uint64_t (*step)(struct object *, uint64_t);
};
struct object {
  const struct class *__ptrauth(ptrauth_key_process_dependent_data, 1, 0x1234) class;
  uint64_t value;
};
static uint64_t adds(struct object *object, uint64_t n) { return object->value += n; }
static uint64_t mixes(struct object *object, uint64_t n) { return object->value ^= n * 7; }
static const struct class classes[2] = {{adds}, {mixes}};

__attribute__((noinline)) static uint64_t fib(uint64_t n) { return n < 2 ? n : fib(n - 1) + fib(n - 2); }

static void say(const char *text, uint64_t number) {
  char line[80], digits[20];
  int length = 0, many = 0;
  while (*text)
    line[length++] = *text++;
  do
    digits[many++] = '0' + number % 10;
  while (number /= 10);
  while (many)
    line[length++] = digits[--many];
  line[length++] = '\n';
  call(64, 1, (long)line, length);
}

__attribute__((used, noreturn)) static void begin(void) {
  sign_data();
  struct object objects[8];
  for (int n = 0; n < 8; n++) {
    objects[n].class = &classes[n % 2];
    objects[n].value = n;
  }
  uint64_t sum = 0;
  for (uint64_t n = 0; n < 1000000; n++)
    sum += objects[n % 8].class->step(&objects[n % 8], n);
  uint64_t plain = (uint64_t)ptrauth_strip(objects[0].class, ptrauth_key_process_dependent_data);
  union {
    const void *pointer;
    uint64_t bits;
  } first;
  __builtin_memcpy(&first, (void *)&objects[0], sizeof first);
  say("fib(25) by signed returns: ", fib(25));
  say("a million calls by signed pointers: ", sum);
  say("bits of a pointer that its signature changed: ", __builtin_popcountll(first.bits ^ plain));
  call(94, 0, 0, 0);
  __builtin_unreachable();
}

__asm__(".globl _start\n_start: mov x29, xzr\n mov x30, xzr\n b begin");
