/* What a C library does without files: sorting, mathematics, printing, copying, jumping and time. */
#include <errno.h>
#include <fcntl.h>
#include <math.h>
#include <setjmp.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>
#include <unistd.h>

static uint32_t seed = 1;

static uint32_t next(void) {
	seed = seed * 1664525u + 1013904223u;
	return seed >> 8;
}

static int compare(const void *a, const void *b) {
	int x = *(const int *)a, y = *(const int *)b;
	return (x > y) - (x < y);
}

static void sort(void) {
	enum { COUNT = 20000 };
	int *numbers = malloc(COUNT * sizeof *numbers);
	for (int i = 0; i < COUNT; i++) numbers[i] = next();
	qsort(numbers, COUNT, sizeof *numbers, compare);
	uint64_t hash = 0;
	for (int i = 0; i < COUNT; i++) hash = hash * 31 + numbers[i];
	printf("sort %llx\n", (unsigned long long)hash);
	free(numbers);
}

static void mathematics(void) {
	double sum = 0;
	for (int i = 1; i < 2000; i++)
		sum += sin(i) * log(i) / sqrt(i) + pow(1.0001, i) - fmod(i, 7.3) + atan2(i, 3);
	printf("math %.17g %a\n", sum, sum);
}

/* Every pair of alignments of memcpy and memmove comes up sooner or later. */
static const char *copy(void) {
	char buffer[4096];
	for (int round = 0; round < 300; round++) {
		size_t from = next() % 64, length = next() % 1500, to = next() % 64;
		for (size_t i = 0; i < length + from; i++) buffer[i] = next();
		char *other = malloc(length + to + 1);
		memcpy(other + to, buffer + from, length);
		if (memcmp(other + to, buffer + from, length)) return "memcpy";
		memmove(buffer + from + 3, buffer + from, length);
		if (memcmp(other + to, buffer + from + 3, length)) return "memmove";
		memset(other + to, 'x', length);
		other[to + length] = 0;
		if (strlen(other + to) != length) return "strlen";
		if (strchr(other + to, 'y')) return "strchr";
		free(other);
	}
	return "right";
}

static void jump(void) {
	jmp_buf here;
	volatile int seen = 0;
	if (!setjmp(here)) {
		seen = 7;
		longjmp(here, 1);
	}
	printf("jump %d\n", seen);
}

static void grow(void) {
	enum { STEP = 10007 };
	char *block = 0;
	for (int i = 1; i < 200; i++) {
		block = realloc(block, i * STEP);
		block[i * STEP - 1] = i;
	}
	for (int i = 1; i < 200; i++)
		if (block[i * STEP - 1] != (char)i) puts("realloc lost a byte");
	free(block);
}

int main(void) {
	sort();
	mathematics();
	printf("print %5.3f %-8s|%08x|%e|%Lf\n", 3.14159, "ab", 0xbeef, 1e-300, 1.25L);
	printf("copy %s\n", copy());
	jump();
	int file = open("/nonexistent", O_RDONLY);
	printf("error %d %s\n", file, strerror(errno));
	char *end;
	printf("read %ld %s %g %llu\n", strtol("-123xyz", &end, 10), end, strtod("2.5e3", 0),
	       strtoull("ffffffffffffffff", 0, 16));
	struct timespec now;
	printf("clock %d\n", clock_gettime(CLOCK_MONOTONIC, &now) == 0 && now.tv_nsec < 1000000000);
	__int128 wide = (__int128)0x123456789abcdefLL * 0xfedcba987654321LL;
	printf("wide %llx %llx %llu\n", (unsigned long long)(wide >> 64), (unsigned long long)wide,
	       (unsigned long long)(wide / 1000003));
	grow();
	return 0;
}
