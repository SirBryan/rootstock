/* kernels [time|ROUNDS [NAME...]]: the inner loops that benchmarks and apps are made of, each a part of its own whose
   answer is known. A part runs once, or ROUNDS times, and says whether the answer is right. With `time` it runs for half
   a second at least and says how long the fastest round took. What compilers find vectors for by themselves is plain C.
   Where programs have the CPU's own instructions written out, as for AES, both CPUs' are written out here too. x86-64 has
   no arithmetic in half precision and no estimate that is the same on all CPUs. There the first of these two works in
   single precision and rounds as it stores, as programs do, with an answer of its own, and the other divides. */
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>
#ifdef __aarch64__
#include <arm_neon.h>
#ifdef __linux__
#include <sys/auxv.h>
#define HAS_I8MM (getauxval(AT_HWCAP2) >> 13 & 1)
#define HAS_USCAT (getauxval(AT_HWCAP) >> 25 & 1)
#else
#define HAS_I8MM 1
#define HAS_USCAT 1
#endif
#else
#include <immintrin.h>
#endif

#define FEW __attribute__((noinline))
#ifdef __aarch64__
#define SAME(arm, x86) arm
#else
#define SAME(arm, x86) x86
#endif

typedef uint8_t u8;
typedef int8_t s8;
typedef uint16_t u16;
typedef int16_t s16;
typedef uint32_t u32;
typedef int32_t s32;
typedef uint64_t u64;
typedef int64_t s64;

static u8 from[1 << 20] __attribute__((aligned(64))), to[1 << 20] __attribute__((aligned(64)));
static u8 spare[1 << 20] __attribute__((aligned(64)));
static u64 state;

static u32 chance(void) {
	state ^= state << 13;
	state ^= state >> 7;
	state ^= state << 17;
	return state >> 24;
}

static void fill(void *at, size_t bytes, u64 seed) {
	u8 *p = at;
	state = seed;
	for (size_t i = 0; i < bytes; i++) p[i] = chance();
}

static u64 sum(const void *at, size_t bytes) {
	const u8 *p = at;
	u64 sum = 0xcbf29ce484222325;
	for (size_t i = 0; i < bytes; i++) sum = (sum ^ p[i]) * 0x100000001b3;
	return sum;
}

static void bytes_first(void) { fill(from, sizeof from, 0x1234567); }

/* aes: AES-128-XTS as a disk has it, sectors of 4 KiB. */
static u8 keys[2][11][16];

static u8 twice(u8 x) { return x << 1 ^ (x >> 7) * 0x1b; }

static void aes_first(void) {
	static u8 box[256];
	u8 p = 1, q = 1;
	do { /* p goes through all bytes but 0, and q is its inverse. */
		p = p ^ twice(p);
		q ^= q << 1;
		q ^= q << 2;
		q ^= q << 4;
		if (q & 0x80) q ^= 9;
		box[p] = q ^ (u8)(q << 1 | q >> 7) ^ (u8)(q << 2 | q >> 6) ^ (u8)(q << 3 | q >> 5) ^ (u8)(q << 4 | q >> 4) ^ 0x63;
	} while (p != 1);
	box[0] = 0x63;
	for (int k = 0; k < 2; k++) {
		u8 *w = keys[k][0], round = 1;
		for (int i = 0; i < 16; i++) w[i] = i * 17 + k * 91;
		for (int i = 16; i < 176; i += 4) {
			u8 t[4];
			memcpy(t, w + i - 4, 4);
			if (i % 16 == 0) {
				u8 first = t[0];
				t[0] = box[t[1]] ^ round;
				t[1] = box[t[2]];
				t[2] = box[t[3]];
				t[3] = box[first];
				round = twice(round);
			}
			for (int j = 0; j < 4; j++) w[i + j] = w[i + j - 16] ^ t[j];
		}
	}
	bytes_first();
}

static void next_tweak(u64 t[2]) {
	u64 over = (s64)t[1] >> 63 & 0x87;
	t[1] = t[1] << 1 | t[0] >> 63;
	t[0] = t[0] << 1 ^ over;
}

#ifdef __aarch64__
__attribute__((target("+aes"))) static void aes_work(void) {
	uint8x16_t k[11], other[11];
	for (int i = 0; i < 11; i++) k[i] = vld1q_u8(keys[0][i]), other[i] = vld1q_u8(keys[1][i]);
	for (size_t sector = 0; sector < sizeof from / 4096; sector++) {
		uint8x16_t t = vreinterpretq_u8_u64(vsetq_lane_u64(sector, vdupq_n_u64(0), 0));
		for (int i = 0; i < 9; i++) t = vaesmcq_u8(vaeseq_u8(t, other[i]));
		t = veorq_u8(vaeseq_u8(t, other[9]), other[10]);
		u64 tweak[2];
		vst1q_u8((u8 *)tweak, t);
		for (size_t at = sector * 4096; at < (sector + 1) * 4096; at += 64) {
			uint8x16_t w[4], b[4];
			for (int i = 0; i < 4; i++) {
				w[i] = vld1q_u8((u8 *)tweak);
				next_tweak(tweak);
				b[i] = veorq_u8(vld1q_u8(from + at + 16 * i), w[i]);
			}
#define ROUND(r) \
	for (int i = 0; i < 4; i++) b[i] = vaesmcq_u8(vaeseq_u8(b[i], k[r]));
			ROUND(0) ROUND(1) ROUND(2) ROUND(3) ROUND(4) ROUND(5) ROUND(6) ROUND(7) ROUND(8)
#undef ROUND
			for (int i = 0; i < 4; i++)
				vst1q_u8(to + at + 16 * i, veorq_u8(veorq_u8(vaeseq_u8(b[i], k[9]), k[10]), w[i]));
		}
	}
}
#else
__attribute__((target("aes"))) static void aes_work(void) {
	__m128i k[11], other[11];
	for (int i = 0; i < 11; i++)
		k[i] = _mm_load_si128((void *)keys[0][i]), other[i] = _mm_load_si128((void *)keys[1][i]);
	for (size_t sector = 0; sector < sizeof from / 4096; sector++) {
		__m128i t = _mm_xor_si128(_mm_cvtsi64_si128(sector), other[0]);
		for (int i = 1; i < 10; i++) t = _mm_aesenc_si128(t, other[i]);
		u64 tweak[2];
		_mm_storeu_si128((void *)tweak, _mm_aesenclast_si128(t, other[10]));
		for (size_t at = sector * 4096; at < (sector + 1) * 4096; at += 128) {
			u64 w[16];
			for (int i = 0; i < 8; i++) w[2 * i] = tweak[0], w[2 * i + 1] = tweak[1], next_tweak(tweak);
#if defined __VAES__ && defined __AVX2__
			enum { WIDE = 4 };
			__m256i b[WIDE], x[WIDE];
			for (int i = 0; i < WIDE; i++) {
				x[i] = _mm256_loadu_si256((void *)(w + 4 * i));
				b[i] = _mm256_xor_si256(_mm256_loadu_si256((void *)(from + at + 32 * i)), x[i]);
				b[i] = _mm256_xor_si256(b[i], _mm256_broadcastsi128_si256(k[0]));
			}
#define ROUND(r) \
	for (int i = 0; i < WIDE; i++) b[i] = _mm256_aesenc_epi128(b[i], _mm256_broadcastsi128_si256(k[r]));
			ROUND(1) ROUND(2) ROUND(3) ROUND(4) ROUND(5) ROUND(6) ROUND(7) ROUND(8) ROUND(9)
#undef ROUND
			for (int i = 0; i < WIDE; i++) {
				b[i] = _mm256_aesenclast_epi128(b[i], _mm256_broadcastsi128_si256(k[10]));
				_mm256_storeu_si256((void *)(to + at + 32 * i), _mm256_xor_si256(b[i], x[i]));
			}
#else
			__m128i b[8];
			for (int i = 0; i < 8; i++) {
				b[i] = _mm_xor_si128(_mm_load_si128((void *)(from + at + 16 * i)), _mm_loadu_si128((void *)(w + 2 * i)));
				b[i] = _mm_xor_si128(b[i], k[0]);
			}
#define ROUND(r) \
	for (int i = 0; i < 8; i++) b[i] = _mm_aesenc_si128(b[i], k[r]);
			ROUND(1) ROUND(2) ROUND(3) ROUND(4) ROUND(5) ROUND(6) ROUND(7) ROUND(8) ROUND(9)
#undef ROUND
			for (int i = 0; i < 8; i++) {
				b[i] = _mm_xor_si128(_mm_aesenclast_si128(b[i], k[10]), _mm_loadu_si128((void *)(w + 2 * i)));
				_mm_store_si128((void *)(to + at + 16 * i), b[i]);
			}
#endif
		}
	}
}
#endif

static u64 to_says(void) { return sum(to, sizeof to); }

/* sha1: of all of it, but for the length at its end. */
static u32 digest[5];

#ifdef __aarch64__
__attribute__((target("+sha2"))) static void sha1_work(void) {
	const u32 first[] = {0x67452301, 0xefcdab89, 0x98badcfe, 0x10325476};
	uint32x4_t abcd = vld1q_u32(first);
	u32 e = 0xc3d2e1f0;
	const uint32x4_t k0 = vdupq_n_u32(0x5a827999), k1 = vdupq_n_u32(0x6ed9eba1);
	const uint32x4_t k2 = vdupq_n_u32(0x8f1bbcdc), k3 = vdupq_n_u32(0xca62c1d6);
	for (size_t at = 0; at < sizeof from; at += 64) {
		uint32x4_t w[4], before = abcd;
		u32 e_before = e, next;
		for (int i = 0; i < 4; i++) w[i] = vreinterpretq_u32_u8(vrev32q_u8(vld1q_u8(from + at + 16 * i)));
#define FOUR(i, how, k) \
	if (i >= 4) \
		w[i & 3] = vsha1su1q_u32(vsha1su0q_u32(w[i & 3], w[(i + 1) & 3], w[(i + 2) & 3]), w[(i + 3) & 3]); \
	next = vsha1h_u32(vgetq_lane_u32(abcd, 0)); \
	abcd = how(abcd, e, vaddq_u32(w[i & 3], k)); \
	e = next;
#define FIVE(i, how, k) FOUR(i, how, k) FOUR((i + 1), how, k) FOUR((i + 2), how, k) FOUR((i + 3), how, k) FOUR((i + 4), how, k)
		FIVE(0, vsha1cq_u32, k0)
		FIVE(5, vsha1pq_u32, k1)
		FIVE(10, vsha1mq_u32, k2)
		FIVE(15, vsha1pq_u32, k3)
#undef FOUR
		abcd = vaddq_u32(abcd, before);
		e += e_before;
	}
	vst1q_u32(digest, abcd);
	digest[4] = e;
}
#else
__attribute__((target("sha,ssse3,sse4.1"))) static void sha1_work(void) {
	__m128i abcd = _mm_set_epi32(0x67452301, 0xefcdab89, 0x98badcfe, 0x10325476), e = _mm_set_epi32(0xc3d2e1f0, 0, 0, 0);
	const __m128i order = _mm_set_epi8(0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15);
	for (size_t at = 0; at < sizeof from; at += 64) {
		__m128i w[4], before = abcd, e_before = e, last = abcd;
		for (int i = 0; i < 4; i++) w[i] = _mm_shuffle_epi8(_mm_load_si128((void *)(from + at + 16 * i)), order);
#define FOUR(i, k) \
	if (i >= 4) \
		w[i & 3] = _mm_sha1msg2_epu32( \
			_mm_xor_si128(_mm_sha1msg1_epu32(w[i & 3], w[(i + 1) & 3]), w[(i + 2) & 3]), w[(i + 3) & 3]); \
	e = i ? _mm_sha1nexte_epu32(last, w[i & 3]) : _mm_add_epi32(e, w[0]); \
	last = abcd; \
	abcd = _mm_sha1rnds4_epu32(abcd, e, k);
#define FIVE(i, k) FOUR(i, k) FOUR((i + 1), k) FOUR((i + 2), k) FOUR((i + 3), k) FOUR((i + 4), k)
		FIVE(0, 0)
		FIVE(5, 1)
		FIVE(10, 2)
		FIVE(15, 3)
#undef FOUR
		e = _mm_sha1nexte_epu32(last, e_before);
		abcd = _mm_add_epi32(abcd, before);
	}
	_mm_storeu_si128((void *)digest, _mm_shuffle_epi32(abcd, 0x1b));
	digest[4] = _mm_extract_epi32(e, 3);
}
#endif

static u64 sha1_says(void) { return sum(digest, sizeof digest); }

/* dot-signed, dot-unsigned, dot-mixed: a layer of a neural net in bytes, 256 sums of 1,024 products. The last needs
   ARM's I8MM, as the next does, which the oldest of Apple's CPUs haven't got. */
static s32 sums[256];

#define DOT(name, a, b, extra) \
	FEW extra static void name(void) { \
		for (int round = 0; round < 40; round++) \
			for (int row = 0; row < 256; row++) { \
				const a *x = (const a *)from + row * 1024; \
				const b *y = (const b *)from + (1 << 19) + round * 1024; \
				s32 sum = 0; \
				for (int i = 0; i < 1024; i++) sum += x[i] * y[i]; \
				sums[row] = round ? sums[row] ^ sum : sum; \
			} \
	}
#ifdef __aarch64__
#define WITH_I8MM __attribute__((target("+i8mm")))
DOT(mixed_with, u8, s8, WITH_I8MM)
#else
#define HAS_I8MM 0
#define WITH_I8MM
#define mixed_with mixed
#endif
DOT(dot_signed, s8, s8, )
DOT(dot_unsigned, u8, u8, )
DOT(mixed, u8, s8, )
static void dot_mixed(void) { (HAS_I8MM ? mixed_with : mixed)(); }
static u64 sums_say(void) { return sum(sums, sizeof sums); }

/* network: the innermost loop of a layer of a neural net in bytes, as libraries for ARM's SDOT have it: four rows of input by eight
   columns of weights, which lie in the order that they are used in, four of each column in turn. */
FEW static void network(void) {
	enum { LONG = 256, TILES = 128 };
	memset(sums, 0, sizeof sums);
	for (int round = 0; round < 24; round++)
		for (int tile = 0; tile < TILES; tile++) {
			const s8 *x = (const s8 *)from + (tile * 7 + round) % 64 * 1024, *y = (const s8 *)from + (1 << 19) + tile * 2048;
			s32 *into = sums + tile % 8 * 32;
#ifdef __aarch64__
			int32x4_t c[8];
			for (int i = 0; i < 8; i++) c[i] = vld1q_s32(into + 4 * i);
			for (int k = 0; k < LONG; k += 16, y += 128) {
				int8x16_t row[4], w0, w1;
				for (int r = 0; r < 4; r++) row[r] = vld1q_s8(x + r * LONG + k);
#define STEP(lane) \
	w0 = vld1q_s8(y + 32 * lane), w1 = vld1q_s8(y + 32 * lane + 16); \
	for (int r = 0; r < 4; r++) \
		c[2 * r] = vdotq_laneq_s32(c[2 * r], w0, row[r], lane), c[2 * r + 1] = vdotq_laneq_s32(c[2 * r + 1], w1, row[r], lane);
				STEP(0) STEP(1) STEP(2) STEP(3)
#undef STEP
			}
			for (int i = 0; i < 8; i++) vst1q_s32(into + 4 * i, c[i]);
#else
			for (int r = 0; r < 4; r++)
				for (int column = 0; column < 8; column++) {
					s32 sum = 0;
					for (int k = 0; k < LONG; k += 4)
						for (int n = 0; n < 4; n++) sum += x[r * LONG + k + n] * y[8 * k + 4 * column + n];
					into[8 * r + column] += sum;
				}
#endif
		}
}

/* rows-four, rows-six, rows-eight: the innermost loop of a product of matrices in single precision, as libraries for ARM have it: so many
   rows of input by eight columns of weights, whose sums stay in registers. With what goes into them that makes 14, 20 and 26 vector
   registers of 16 bytes. All numbers are small and whole, so the sums are the same whether a CPU rounds once for each product or twice. */
enum { DEEP = 256 };
typedef float eight[8];
static float inputs[8][8 * DEEP] __attribute__((aligned(64)));
static eight weights[8][DEEP] __attribute__((aligned(64))), rows[64][8] __attribute__((aligned(64)));

static void rows_first(void) {
	bytes_first();
	const s8 *next = (const s8 *)from;
	for (int i = 0; i < 8; i++)
		for (int k = 0; k < 8 * DEEP; k++) inputs[i][k] = *next++;
	for (int i = 0; i < 8; i++)
		for (int k = 0; k < DEEP; k++)
			for (int column = 0; column < 8; column++) weights[i][k][column] = *next++;
	memset(rows, 0, sizeof rows);
}

#ifdef __aarch64__
enum { AT_ONCE = 4 };
#define SUMS(r) float32x4_t s##r = vdupq_n_f32(0), t##r = s##r;
#define INPUT(r) float32x4_t x##r = vld1q_f32(x + r * DEEP + k);
#define ADD_LANE(r, n) s##r = vfmaq_laneq_f32(s##r, w0, x##r, n), t##r = vfmaq_laneq_f32(t##r, w1, x##r, n);
#define WEIGHTS(n) w0 = vld1q_f32(y[k + n]), w1 = vld1q_f32(y[k + n] + 4);
#define STORE(r) vst1q_f32(into[r], s##r), vst1q_f32(into[r] + 4, t##r);
#define ADD_0(r) ADD_LANE(r, 0)
#define ADD_1(r) ADD_LANE(r, 1)
#define ADD_2(r) ADD_LANE(r, 2)
#define ADD_3(r) ADD_LANE(r, 3)
#define TURN(EACH) float32x4_t w0, w1; EACH(INPUT) WEIGHTS(0) EACH(ADD_0) WEIGHTS(1) EACH(ADD_1) WEIGHTS(2) EACH(ADD_2) WEIGHTS(3) EACH(ADD_3)
#else
enum { AT_ONCE = 1 };
typedef float floats __attribute__((vector_size(32)));
#ifdef __FMA__
#define ADD_ROW(r) s##r = _mm256_fmadd_ps(*w, _mm256_set1_ps(x[r * DEEP + k]), s##r);
#else
#define ADD_ROW(r) s##r += *w * x[r * DEEP + k];
#endif
#define SUMS(r) floats s##r = {0};
#define STORE(r) memcpy(into[r], &s##r, sizeof s##r);
#define TURN(EACH) const floats *w = (const floats *)y[k]; EACH(ADD_ROW)
#endif
#define ROWS(name, EACH) \
	FEW static void name(const float *x, const eight *y, eight *into) { \
		EACH(SUMS) \
		for (int k = 0; k < DEEP; k += AT_ONCE) { TURN(EACH) } \
		EACH(STORE) \
	}
#define FOUR(what) what(0) what(1) what(2) what(3)
#define SIX(what) FOUR(what) what(4) what(5)
#define EIGHT(what) SIX(what) what(6) what(7)
ROWS(four_rows, FOUR)
ROWS(six_rows, SIX)
ROWS(eight_rows, EIGHT)
static void rows_four(void) {
	for (int round = 0; round < 16; round++)
		for (int i = 0; i < 64; i++) four_rows(inputs[i / 8], weights[i % 8], rows[i]);
}
static void rows_six(void) {
	for (int round = 0; round < 16; round++)
		for (int i = 0; i < 64; i++) six_rows(inputs[i / 8], weights[i % 8], rows[i]);
}
static void rows_eight(void) {
	for (int round = 0; round < 16; round++)
		for (int i = 0; i < 64; i++) eight_rows(inputs[i / 8], weights[i % 8], rows[i]);
}
static u64 rows_say(void) { return sum(rows, sizeof rows); }

/* layer: `network` again with ARM's I8MM, where one instruction multiplies two rows by two columns, eight bytes of each: four rows of input,
   two in a register, by eight columns of weights. */
FEW static void layer_without(void) {
	enum { LONG = 256, TILES = 128 };
	for (int round = 0; round < 24; round++)
		for (int tile = 0; tile < TILES; tile++) {
			const s8 *x = (const s8 *)from + (tile * 7 + round) % 64 * 1024, *y = (const s8 *)from + (1 << 19) + tile * 2048;
			s32 *into = sums + tile % 8 * 32;
			for (int row = 0; row < 4; row++)
				for (int column = 0; column < 8; column++) {
					s32 sum = 0;
					for (int k = 0; k < LONG; k += 8)
						for (int n = 0; n < 8; n++) sum += x[4 * k + 8 * row + n] * y[8 * k + 8 * column + n];
					into[row / 2 * 16 + column / 2 * 4 + row % 2 * 2 + column % 2] += sum;
				}
		}
}
#ifdef __aarch64__
FEW WITH_I8MM static void layer_with(void) {
	enum { LONG = 256, TILES = 128 };
	for (int round = 0; round < 24; round++)
		for (int tile = 0; tile < TILES; tile++) {
			const s8 *x = (const s8 *)from + (tile * 7 + round) % 64 * 1024, *y = (const s8 *)from + (1 << 19) + tile * 2048;
			s32 *into = sums + tile % 8 * 32;
			int32x4_t c[8];
			for (int i = 0; i < 8; i++) c[i] = vld1q_s32(into + 4 * i);
			for (int k = 0; k < LONG; k += 8, x += 32, y += 64) {
				int8x16_t rows[2], columns[4];
				for (int i = 0; i < 2; i++) rows[i] = vld1q_s8(x + 16 * i);
				for (int i = 0; i < 4; i++) columns[i] = vld1q_s8(y + 16 * i);
				for (int i = 0; i < 8; i++) c[i] = vmmlaq_s32(c[i], rows[i / 4], columns[i % 4]);
			}
			for (int i = 0; i < 8; i++) vst1q_s32(into + 4 * i, c[i]);
		}
}
#else
#define layer_with layer_without
#endif
static void layer(void) {
	memset(sums, 0, sizeof sums);
	(HAS_I8MM ? layer_with : layer_without)();
}

/* matrix-bytes: the product of two matrices of bytes, 64 by 512 and 512 by 64, laid out in pieces of 2 by 8. */
FEW static void product(void) {
	for (int i = 0; i < 64; i += 2)
		for (int j = 0; j < 64; j += 2) {
			s32 into[2][2] = {0};
			for (int k = 0; k < 64; k++) {
				const s8 *x = (const s8 *)from + i * 512 + k * 16, *y = (const s8 *)from + (1 << 19) + j * 512 + k * 16;
				for (int a = 0; a < 2; a++)
					for (int b = 0; b < 2; b++) {
						s32 sum = 0;
						for (int n = 0; n < 8; n++) sum += x[8 * a + n] * y[8 * b + n];
						into[a][b] += sum;
					}
			}
			for (int a = 0; a < 2; a++)
				for (int b = 0; b < 2; b++) ((s32 *)to)[(i + a) * 64 + j + b] = into[a][b];
		}
}
#ifdef __aarch64__
FEW WITH_I8MM static void product_with(void) {
	for (int i = 0; i < 64; i += 4)
		for (int j = 0; j < 64; j += 4) {
			int32x4_t s[2][2] = {{vdupq_n_s32(0), vdupq_n_s32(0)}, {vdupq_n_s32(0), vdupq_n_s32(0)}};
			for (int k = 0; k < 64; k++) {
				const s8 *x = (const s8 *)from + i * 512 + k * 16, *y = (const s8 *)from + (1 << 19) + j * 512 + k * 16;
				int8x16_t x0 = vld1q_s8(x), x1 = vld1q_s8(x + 1024), y0 = vld1q_s8(y), y1 = vld1q_s8(y + 1024);
				s[0][0] = vmmlaq_s32(s[0][0], x0, y0);
				s[0][1] = vmmlaq_s32(s[0][1], x0, y1);
				s[1][0] = vmmlaq_s32(s[1][0], x1, y0);
				s[1][1] = vmmlaq_s32(s[1][1], x1, y1);
			}
			for (int a = 0; a < 2; a++)
				for (int b = 0; b < 2; b++) {
					s32 *at = (s32 *)to + (i + 2 * a) * 64 + j + 2 * b;
					vst1_s32(at, vget_low_s32(s[a][b]));
					vst1_s32(at + 64, vget_high_s32(s[a][b]));
				}
		}
}
#else
#define product_with product
#endif
static void matrix_work(void) {
	for (int round = 0; round < 16; round++) (HAS_I8MM ? product_with : product)();
}
static u64 matrix_says(void) { return sum(to, 64 * 64 * 4); }

/* half: a picture of 512 by 256 pixels in half precision is blurred, given a curve and written as bytes. */
enum { ACROSS = 512, DOWN = 256 };
#ifdef __aarch64__
typedef __fp16 half;
#define ARITHMETIC __attribute__((target("+fp16")))
FEW ARITHMETIC static void half_work(void) {
	const half *in = (const half *)spare;
	static half row[DOWN][ACROSS];
	const float16x8_t outer = vdupq_n_f16(0.0625f), inner = vdupq_n_f16(0.25f), middle = vdupq_n_f16(0.375f);
	for (int y = 0; y < DOWN; y++)
		for (int x = 0; x < ACROSS; x += 8) {
			const half *p = in + y * ACROSS + x + 8;
			float16x8_t s = vmulq_f16(vaddq_f16(vld1q_f16(p - 2), vld1q_f16(p + 2)), outer);
			s = vfmaq_f16(s, vaddq_f16(vld1q_f16(p - 1), vld1q_f16(p + 1)), inner);
			vst1q_f16(row[y] + x, vfmaq_f16(s, vld1q_f16(p), middle));
		}
	const float16x8_t one = vdupq_n_f16(1), full = vdupq_n_f16(255);
	for (int y = 2; y < DOWN - 2; y++)
		for (int x = 0; x < ACROSS; x += 8) {
			float16x8_t s = vmulq_f16(vaddq_f16(vld1q_f16(row[y - 2] + x), vld1q_f16(row[y + 2] + x)), outer);
			s = vfmaq_f16(s, vaddq_f16(vld1q_f16(row[y - 1] + x), vld1q_f16(row[y + 1] + x)), inner);
			s = vfmaq_f16(s, vld1q_f16(row[y] + x), middle);
			s = vminq_f16(vmulq_f16(vdivq_f16(s, vaddq_f16(s, one)), full), full);
			vst1_u8(to + y * ACROSS + x, vqmovn_u16(vcvtaq_u16_f16(s)));
		}
}
#else
typedef u16 half;
static inline float wider(u16 h) { /* for numbers that aren't tiny */
	u32 bits = (h & 0x7fff) + 0x1c000;
	union { u32 u; float f; } is = {h & 0x7fff ? bits << 13 | (h & 0x8000u) << 16 : 0};
	return is.f;
}
static inline u16 narrower(float f) {
	union { float f; u32 u; } is = {f};
	return is.u ? ((is.u + 0xfff + (is.u >> 13 & 1)) >> 13) - 0x1c000 : 0;
}
FEW static void widen(float *out, const u16 *in, int n) {
	int i = 0;
#ifdef __F16C__
	for (; i + 8 <= n; i += 8) _mm256_storeu_ps(out + i, _mm256_cvtph_ps(_mm_loadu_si128((void *)(in + i))));
#endif
	for (; i < n; i++) out[i] = wider(in[i]);
}
FEW static void narrow(u16 *out, const float *in, int n) {
	int i = 0;
#ifdef __F16C__
	for (; i + 8 <= n; i += 8) _mm_storeu_si128((void *)(out + i), _mm256_cvtps_ph(_mm256_loadu_ps(in + i), 0));
#endif
	for (; i < n; i++) out[i] = narrower(in[i]);
}
FEW static void half_work(void) {
	const half *in = (const half *)spare;
	static half row[DOWN][ACROSS];
	static float wide[ACROSS + 16], out[ACROSS], rows[5][ACROSS];
	for (int y = 0; y < DOWN; y++) {
		widen(wide, in + y * ACROSS, ACROSS + 16);
		for (int x = 0; x < ACROSS; x++) {
			const float *p = wide + x + 8;
			out[x] = (p[-2] + p[2]) * 0.0625f + (p[-1] + p[1]) * 0.25f + p[0] * 0.375f;
		}
		narrow(row[y], out, ACROSS);
	}
	for (int y = 0; y < 4; y++) widen(rows[y], row[y], ACROSS);
	for (int y = 2; y < DOWN - 2; y++) {
		widen(rows[(y + 2) % 5], row[y + 2], ACROSS);
		const float *a = rows[(y + 3) % 5], *b = rows[(y + 4) % 5], *c = rows[y % 5], *d = rows[(y + 1) % 5];
		const float *e = rows[(y + 2) % 5];
		u8 *into = to + y * ACROSS;
		for (int x = 0; x < ACROSS; x++) {
			float s = (a[x] + e[x]) * 0.0625f + (b[x] + d[x]) * 0.25f + c[x] * 0.375f;
			s = s / (s + 1) * 255 + 0.5f;
			into[x] = (s32)(s < 255 ? s : 255);
		}
	}
}
#endif
static void half_first(void) {
	u16 *at = (u16 *)spare;
	state = 99;
	for (int i = 0; i < ACROSS * DOWN + 16; i++) at[i] = 0x3400 + chance() % 0x1000; /* from 0.25 to 4 */
	memset(to, 0, ACROSS * DOWN);
}
static u64 half_says(void) { return sum(to, ACROSS * DOWN); }

/* pixels: a picture of 640 by 400 in three bytes a pixel becomes one of four, with red and blue changed and all of it opaque, and that one is
   laid half over another in three bytes, where it isn't clear, as drawing and saving pictures do. */
enum { PIXELS = 640 * 400 };
FEW static void to_four(u8 *restrict out, const u8 *restrict in) {
	for (int i = 0; i < PIXELS; i++) {
		out[4 * i] = in[3 * i + 2];
		out[4 * i + 1] = in[3 * i + 1];
		out[4 * i + 2] = in[3 * i];
		out[4 * i + 3] = 255;
	}
}
FEW static void half_over(u8 *restrict out, const u8 *restrict in) {
#ifdef __aarch64__
	for (int i = 0; i < PIXELS; i += 16) {
		uint8x16x4_t over = vld4q_u8(in + 4 * i);
		uint8x16x3_t under = vld3q_u8(out + 3 * i);
		uint8x16_t clear = vcltq_u8(over.val[3], vdupq_n_u8(128));
		for (int c = 0; c < 3; c++) under.val[c] = vbslq_u8(clear, under.val[c], vrhaddq_u8(under.val[c], over.val[2 - c]));
		vst3q_u8(out + 3 * i, under);
	}
#else
	for (int i = 0; i < PIXELS; i++)
		for (int c = 0; c < 3; c++)
			if (in[4 * i + 3] > 127) out[3 * i + c] = (out[3 * i + c] + in[4 * i + 2 - c] + 1) >> 1;
#endif
}
static void pixels_first(void) {
	bytes_first();
	memset(spare, 0, sizeof spare);
	memset(to, 0, sizeof to);
}
static void pixels_work(void) {
	memset(to, 0, 3 * PIXELS);
	to_four(spare, from);
	half_over(to, spare);
}
static u64 pixels_say(void) { return sum(spare, 4 * PIXELS) ^ sum(to, 3 * PIXELS); }

/* jpeg: the second half of a decoder: 8 by 8 pieces are turned back into pixels, colours are made twice as wide, and
   all of it becomes RGBA. */
enum { PIECES = 512 };
static s16 parts[3][PIECES][64];
static u8 planes[3][PIECES * 64];

static inline u8 byte(s32 x) { return x < 0 ? 0 : x > 255 ? 255 : x; }

#define PASS(in, out, step, along, round, shift) \
	for (int i = 0; i < 8; i++) { \
		s32 a = in[i * along], b = in[i * along + step], c = in[i * along + 2 * step], d = in[i * along + 3 * step]; \
		s32 e = in[i * along + 4 * step], f = in[i * along + 5 * step], g = in[i * along + 6 * step], h = in[i * along + 7 * step]; \
		s32 z = (c + g) * 4433, even2 = z - g * 15137, even3 = z + c * 6270; \
		s32 even0 = (a + e) * 8192, even1 = (a - e) * 8192; \
		s32 t10 = even0 + even3, t13 = even0 - even3, t11 = even1 + even2, t12 = even1 - even2; \
		s32 z1 = (h + b) * -7373, z2 = (f + d) * -20995, z3 = h + d, z4 = f + b, z5 = (z3 + z4) * 9633; \
		z3 = z3 * -16069 + z5; \
		z4 = z4 * -3196 + z5; \
		s32 o0 = h * 2446 + z1 + z3, o1 = f * 16819 + z2 + z4, o2 = d * 25172 + z2 + z3, o3 = b * 12299 + z1 + z4; \
		out(0, t10 + o3, round, shift) out(7, t10 - o3, round, shift) out(1, t11 + o2, round, shift) \
		out(6, t11 - o2, round, shift) out(2, t12 + o1, round, shift) out(5, t12 - o1, round, shift) \
		out(3, t13 + o0, round, shift) out(4, t13 - o0, round, shift) \
	}
#define ACROSS_IT(n, x, round, shift) half_way[n * 8 + i] = (x + round) >> shift;
#define PIXEL(n, x, round, shift) pixel[n * 8 + i] = byte((x + round) >> shift);

FEW static void back(const s16 *in, u8 *pixel) {
	s32 half_way[64], turned[64];
	PASS(in, ACROSS_IT, 8, 1, 1024, 11)
	for (int i = 0; i < 8; i++)
		for (int j = 0; j < 8; j++) turned[j * 8 + i] = half_way[i * 8 + j];
	PASS(turned, PIXEL, 8, 1, (257 << 17), 18)
}

FEW static void wider_colours(const u8 *in, u8 *out, int n) {
	for (int i = 1; i < n - 1; i++) {
		out[2 * i] = (in[i] * 3 + in[i - 1] + 1) >> 2;
		out[2 * i + 1] = (in[i] * 3 + in[i + 1] + 2) >> 2;
	}
	out[0] = out[1] = in[0];
	out[2 * n - 2] = out[2 * n - 1] = in[n - 1];
}

FEW static void colours(const u8 *restrict y, const u8 *restrict cb, const u8 *restrict cr, u8 *restrict out, int n) {
	for (int i = 0; i < n; i++) {
		s32 l = (y[i] << 14) + 8192, b = cb[i] - 128, r = cr[i] - 128;
		out[4 * i] = byte((l + 22970 * r) >> 14);
		out[4 * i + 1] = byte((l - 5638 * b - 11700 * r) >> 14);
		out[4 * i + 2] = byte((l + 29032 * b) >> 14);
		out[4 * i + 3] = 255;
	}
}

static void jpeg_first(void) {
	state = 7;
	memset(parts, 0, sizeof parts);
	for (int c = 0; c < 3; c++)
		for (int p = 0; p < PIECES; p++) {
			parts[c][p][0] = chance() % 1024 - 512;
			for (int i = 0; i < 12; i++) parts[c][p][(chance() % 5) * 8 + chance() % 5] = (s32)(chance() % 200) - 100;
		}
}

static void jpeg_work(void) {
	static u8 cb[PIECES * 64], cr[PIECES * 64];
	for (int round = 0; round < 4; round++) {
		for (int c = 0; c < 3; c++)
			for (int p = 0; p < (c ? PIECES / 2 : PIECES); p++) back(parts[c][p], planes[c] + p * 64);
		for (int row = 0; row < PIECES * 64; row += 1024) {
			wider_colours(planes[1] + row / 2, cb + row, 512);
			wider_colours(planes[2] + row / 2, cr + row, 512);
			colours(planes[0] + row, cb + row, cr + row, to + row * 4, 1024);
		}
	}
}
static u64 jpeg_says(void) { return sum(to, PIECES * 64 * 4); }

/* png: the four filters of a picture's rows undone, RGBA, 1,024 by 256 pixels. Each pixel needs the one before. */
enum { ROW = 4096 };
#ifdef __aarch64__
typedef uint8x8_t pixel;
static inline pixel get(const u8 *at) {
	u32 word;
	memcpy(&word, at, 4);
	return vreinterpret_u8_u32(vdup_n_u32(word));
}
static inline void put(u8 *at, pixel p) {
	u32 word = vget_lane_u32(vreinterpret_u32_u8(p), 0);
	memcpy(at, &word, 4);
}
static inline pixel plus(pixel a, pixel b) { return vadd_u8(a, b); }
static inline pixel mean(pixel a, pixel b) { return vhadd_u8(a, b); }
static inline pixel paeth(pixel a, pixel b, pixel c) {
	uint16x8_t pa = vabdl_u8(b, c), pb = vabdl_u8(a, c), pc = vabdq_u16(vaddl_u8(a, b), vaddl_u8(c, c));
	uint16x8_t is_a = vandq_u16(vcleq_u16(pa, pb), vcleq_u16(pa, pc)), is_b = vcleq_u16(pb, pc);
	return vbsl_u8(vmovn_u16(is_a), a, vbsl_u8(vmovn_u16(is_b), b, c));
}
#else
typedef __m128i pixel;
static inline pixel get(const u8 *at) {
	s32 word;
	memcpy(&word, at, 4);
	return _mm_cvtsi32_si128(word);
}
static inline void put(u8 *at, pixel p) {
	s32 word = _mm_cvtsi128_si32(p);
	memcpy(at, &word, 4);
}
static inline pixel plus(pixel a, pixel b) { return _mm_add_epi8(a, b); }
static inline pixel mean(pixel a, pixel b) {
	return _mm_sub_epi8(_mm_avg_epu8(a, b), _mm_and_si128(_mm_xor_si128(a, b), _mm_set1_epi8(1)));
}
static inline pixel paeth(pixel a, pixel b, pixel c) {
	const __m128i none = _mm_setzero_si128();
	a = _mm_unpacklo_epi8(a, none), b = _mm_unpacklo_epi8(b, none), c = _mm_unpacklo_epi8(c, none);
	__m128i pa = _mm_sub_epi16(b, c), pb = _mm_sub_epi16(a, c), pc = _mm_add_epi16(pa, pb);
	pa = _mm_max_epi16(pa, _mm_sub_epi16(none, pa));
	pb = _mm_max_epi16(pb, _mm_sub_epi16(none, pb));
	pc = _mm_max_epi16(pc, _mm_sub_epi16(none, pc));
	__m128i not_a = _mm_or_si128(_mm_cmpgt_epi16(pa, pb), _mm_cmpgt_epi16(pa, pc)), not_b = _mm_cmpgt_epi16(pb, pc);
	__m128i other = _mm_or_si128(_mm_andnot_si128(not_b, b), _mm_and_si128(not_b, c));
	other = _mm_or_si128(_mm_andnot_si128(not_a, a), _mm_and_si128(not_a, other));
	return _mm_packus_epi16(other, other);
}
#endif

static void png_work(void) {
	for (int y = 1; y < 256; y++) {
		const u8 *in = from + y * ROW, *up = to + (y - 1) * ROW;
		u8 *out = to + y * ROW;
		pixel a = get(spare), c = a;
		switch (y % 4) {
		case 0:
			for (int x = 0; x < ROW; x += 4) a = plus(get(in + x), a), put(out + x, a);
			break;
		case 1:
			for (int x = 0; x < ROW; x++) out[x] = in[x] + up[x];
			break;
		case 2:
			for (int x = 0; x < ROW; x += 4) a = plus(get(in + x), mean(a, get(up + x))), put(out + x, a);
			break;
		default:
			for (int x = 0; x < ROW; x += 4) {
				pixel b = get(up + x);
				a = plus(get(in + x), paeth(a, b, c)), c = b;
				put(out + x, a);
			}
		}
	}
}
static void png_first(void) {
	bytes_first();
	memset(spare, 0, 4);
	memset(to, 0, ROW);
}

/* video: what an encoder does most: where a piece of 16 by 16 pixels came from by sums of differences, pixels between
   pixels by eight taps, and the size of what is left by Hadamard's transform. */
enum { WIDTH = 1024 };
static s32 found[3];

FEW static u32 differences(const u8 *a, const u8 *b) {
	u32 sum = 0;
	for (int y = 0; y < 16; y++)
		for (int x = 0; x < 16; x++) sum += abs(a[y * WIDTH + x] - b[y * WIDTH + x]);
	return sum;
}

FEW static void between(const u8 *in, u8 *out, int step) {
	for (int y = 0; y < 16; y++)
		for (int x = 0; x < 16; x++) {
			const u8 *p = in + y * WIDTH + x;
			s32 s = -p[-3 * step] + 4 * p[-2 * step] - 11 * p[-step] + 40 * p[0] + 40 * p[step] - 11 * p[2 * step] +
				4 * p[3 * step] - p[4 * step];
			out[y * WIDTH + x] = byte((s + 32) >> 6);
		}
}

FEW static u32 hadamard(const u8 *a, const u8 *b) {
	s16 m[8][8], n[8][8];
	for (int y = 0; y < 8; y++)
		for (int x = 0; x < 8; x++) m[y][x] = a[y * WIDTH + x] - b[y * WIDTH + x];
	for (int turn = 0; turn < 2; turn++) {
		for (int half = 4; half; half /= 2)
			for (int y = 0; y < 8; y++)
				if (!(y & half))
					for (int x = 0; x < 8; x++) {
						s16 p = m[y][x], q = m[y + half][x];
						m[y][x] = p + q, m[y + half][x] = p - q;
					}
		for (int y = 0; y < 8; y++)
			for (int x = 0; x < 8; x++) n[x][y] = m[y][x];
		memcpy(m, n, sizeof m);
	}
	u32 sum = 0;
	for (int y = 0; y < 8; y++)
		for (int x = 0; x < 8; x++) sum += abs(m[y][x]);
	return (sum + 2) >> 2;
}

static void video_first(void) {
	/* A picture of slopes with some noise, and the same moved by (5, 3). */
	state = 3;
	for (int y = 0; y < 512; y++)
		for (int x = 0; x < WIDTH; x++) from[y * WIDTH + x] = (x * 3 + y * 5) / 8 + (x * y >> 9) + chance() % 24;
	for (int y = 0; y < 512; y++)
		for (int x = 0; x < WIDTH; x++)
			from[(1 << 19) + y * WIDTH + x] = from[(y + 3) % 512 * WIDTH + (x + 5) % WIDTH] + chance() % 4;
}

static void video_work(void) {
	const u8 *old = from, *new = from + (1 << 19);
	memset(found, 0, sizeof found);
	for (int y = 32; y < 480; y += 112)
		for (int x = 32; x < WIDTH - 48; x += 64) {
			const u8 *here = new + y * WIDTH + x, *best = here;
			u32 least = ~0u;
			for (int dy = -8; dy <= 8; dy++)
				for (int dx = -8; dx <= 8; dx++) {
					const u8 *there = old + (y + dy) * WIDTH + x + dx;
					u32 is = differences(here, there);
					if (is < least) least = is, best = there;
				}
			u8 *halves = spare + (y - 16) * WIDTH + x;
			between(best, halves, 1);
			between(best, halves + 32 * WIDTH, WIDTH);
			found[0] += least;
			found[1] += best - (old + y * WIDTH + x);
			for (int i = 0; i < 4; i++) {
				int at = (i & 1) * 8 + (i >> 1) * 8 * WIDTH;
				found[2] += hadamard(here + at, best + at) + hadamard(here + at, halves + at) +
					hadamard(here + at, halves + 32 * WIDTH + at);
			}
		}
}
static u64 video_says(void) { return sum(found, sizeof found); }

/* ray: 64 rays at once meet 24 balls and a floor; the nearest is chosen without a branch, and gets light and shadow. */
enum { RAYS = 64, BALLS = 24, SIDE = 128 };
static float balls[BALLS][4];

static inline float root(float x) { return __builtin_sqrtf(x); }

FEW static void nearest(const float *restrict ox, const float *restrict oy, const float *restrict oz, const float *restrict dx,
	const float *restrict dy, const float *restrict dz, float *restrict far, s32 *restrict which) {
	for (int n = 0; n < BALLS; n++) {
		float cx = balls[n][0], cy = balls[n][1], cz = balls[n][2], r = balls[n][3] * balls[n][3];
		for (int i = 0; i < RAYS; i++) {
			float x = cx - ox[i], y = cy - oy[i], z = cz - oz[i];
			float b = x * dx[i] + y * dy[i] + z * dz[i], c = x * x + y * y + z * z - r, d = b * b - c;
			float s = root(d > 0 ? d : 0), t = b - s, u = b + s;
			t = t > 0.001f ? t : u;
			int hit = (d > 0) & (t > 0.001f) & (t < far[i]);
			far[i] = hit ? t : far[i];
			which[i] = hit ? n : which[i];
		}
	}
}

static void ray_first(void) {
	state = 21;
	for (int n = 0; n < BALLS; n++) {
		balls[n][0] = (s32)(chance() % 1024 - 512) / 128.0f;
		balls[n][1] = (s32)(chance() % 512) / 128.0f - 1;
		balls[n][2] = (s32)(chance() % 1024) / 128.0f + 4;
		balls[n][3] = (chance() % 128 + 32) / 128.0f;
	}
}

static void ray_work(void) {
	float ox[RAYS], oy[RAYS], oz[RAYS], dx[RAYS], dy[RAYS], dz[RAYS], far[RAYS], light[RAYS];
	s32 which[RAYS];
	for (int row = 0; row < SIDE; row++)
		for (int first = 0; first < SIDE; first += RAYS) {
			for (int i = 0; i < RAYS; i++) {
				float x = (first + i - SIDE / 2) / 96.0f, y = (SIDE / 2 - row) / 96.0f, long_ = root(x * x + y * y + 1);
				ox[i] = 0, oy[i] = 1, oz[i] = -3, dx[i] = x / long_, dy[i] = y / long_, dz[i] = 1 / long_;
				float floor = -2 / dy[i];
				far[i] = floor > 0 ? floor : 1000;
				which[i] = floor > 0 ? BALLS : -1;
			}
			nearest(ox, oy, oz, dx, dy, dz, far, which);
			for (int i = 0; i < RAYS; i++) {
				float px = ox[i] + dx[i] * far[i], py = oy[i] + dy[i] * far[i], pz = oz[i] + dz[i] * far[i];
				const float *ball = balls[which[i] >= 0 && which[i] < BALLS ? which[i] : 0];
				float nx = (px - ball[0]) / ball[3], ny = (py - ball[1]) / ball[3], nz = (pz - ball[2]) / ball[3];
				int is_ball = which[i] >= 0 && which[i] < BALLS;
				nx = is_ball ? nx : 0, ny = is_ball ? ny : 1, nz = is_ball ? nz : 0;
				float l = nx * 0.48f + ny * 0.8f - nz * 0.36f;
				light[i] = which[i] < 0 ? 0.25f : l > 0 ? l * 0.9f + 0.1f : 0.1f;
				ox[i] = px + nx * 0.01f, oy[i] = py + ny * 0.01f, oz[i] = pz + nz * 0.01f;
				dx[i] = 0.48f, dy[i] = 0.8f, dz[i] = -0.36f, far[i] = 1000, which[i] = -1;
			}
			nearest(ox, oy, oz, dx, dy, dz, far, which);
			for (int i = 0; i < RAYS; i++) {
				float l = which[i] >= 0 ? light[i] * 0.5f : light[i];
				to[row * SIDE + first + i] = (s32)(root(l > 0 ? l : 0) * 255);
			}
		}
}
static u64 ray_says(void) { return sum(to, SIDE * SIDE); }

/* estimates: 64 Ki directions made one long, on ARM by its estimate of 1/sqrt and two steps of Newton's. */
enum { DIRECTIONS = 1 << 16 };
FEW static void estimates_work(void) {
	const float *x = (const float *)spare, *y = x + DIRECTIONS, *z = y + DIRECTIONS;
	s8 *out = (s8 *)to;
#ifdef __aarch64__
	for (int i = 0; i < DIRECTIONS; i += 8) {
		int16x8_t all[3];
		float32x4_t r[2];
		for (int n = 0; n < 2; n++) {
			float32x4_t a = vld1q_f32(x + i + 4 * n), b = vld1q_f32(y + i + 4 * n), c = vld1q_f32(z + i + 4 * n);
			float32x4_t square = vfmaq_f32(vfmaq_f32(vmulq_f32(a, a), b, b), c, c);
			r[n] = vrsqrteq_f32(square);
			r[n] = vmulq_f32(r[n], vrsqrtsq_f32(vmulq_f32(square, r[n]), r[n]));
			r[n] = vmulq_f32(r[n], vrsqrtsq_f32(vmulq_f32(square, r[n]), r[n]));
			r[n] = vmulq_n_f32(r[n], 127);
		}
		const float *from_[3] = {x + i, y + i, z + i};
		for (int c = 0; c < 3; c++)
			all[c] = vcombine_s16(vqmovn_s32(vcvtnq_s32_f32(vmulq_f32(vld1q_f32(from_[c]), r[0]))),
				vqmovn_s32(vcvtnq_s32_f32(vmulq_f32(vld1q_f32(from_[c] + 4), r[1]))));
		int8x8x4_t bytes = {{vqmovn_s16(all[0]), vqmovn_s16(all[1]), vqmovn_s16(all[2]), vdup_n_s8(0)}};
		vst4_s8(out + 4 * i, bytes);
	}
#else
	for (int i = 0; i < DIRECTIONS; i++) {
		float r = 127 / root(x[i] * x[i] + y[i] * y[i] + z[i] * z[i]);
		float a = x[i] * r, b = y[i] * r, c = z[i] * r;
		out[4 * i] = (s32)(a + (a < 0 ? -0.5f : 0.5f)), out[4 * i + 1] = (s32)(b + (b < 0 ? -0.5f : 0.5f));
		out[4 * i + 2] = (s32)(c + (c < 0 ? -0.5f : 0.5f)), out[4 * i + 3] = 0;
	}
#endif
}
static void estimates_first(void) {
	float *at = (float *)spare;
	state = 5;
	for (int i = 0; i < 3 * DIRECTIONS; i++) at[i] = (s32)(chance() % 4001 - 2000) / 64.0f + 0.001f;
}
static u64 estimates_say(void) { return sum(to, 4 * DIRECTIONS); }

/* tones: 256 by 64 pixels of a photo with much light and dark get the curves of a screen, one number at a time: each goes by x to the
   power of y, which is a function of its own, in single precision outside and in double inside, as a system's library has it. */
enum { TONES = 256 * 64 };
static struct {
	double by, log;
} pieces[16];
static u64 roots[32];

#if defined __aarch64__ || defined __FMA__
#define PRODUCT_AND(a, b, c) __builtin_fma(a, b, c)
#else
#define PRODUCT_AND(a, b, c) ((a) * (b) + (c))
#endif

static double log_of(double x) { /* of 2, for x near 1 */
	double t = (x - 1) / (x + 1), by = t, sum = 0;
	for (int n = 1; n < 40; n += 2, by *= t * t) sum += by / n;
	return sum * 2.8853900817779268;
}

static void tones_first(void) {
	bytes_first();
	for (int i = 0; i < 16; i++) { /* 0.75 to 1.5 */
		double middle = i < 8 ? 1 + (i + 0.5) / 16 : (1 + (i + 0.5) / 16) / 2;
		pieces[i].by = 1 / middle, pieces[i].log = log_of(middle);
	}
	double step = 2, root = 1;
	for (int i = 0; i < 5; i++) step = __builtin_sqrt(step);
	for (u64 i = 0; i < 32; i++, root *= step) memcpy(roots + i, &root, 8), roots[i] -= i << 47;
}

FEW static float power(float x, float y) {
	u32 bits, much;
	memcpy(&bits, &x, 4), memcpy(&much, &y, 4);
	if (bits - 0x800000 >= 0x7f800000 - 0x800000 || 2 * much - 1 >= 0xfeffffff) return x == 0 ? 0 : x;
	int at = bits >> 19 & 15;
	u32 whole = (bits >> 23) - 127 + (at >= 8), rest = bits - (whole << 23);
	float part;
	memcpy(&part, &rest, 4);
	double r = PRODUCT_AND((double)part, pieces[at].by, -1.0), log = pieces[at].log + (double)(s32)whole, square = r * r;
	double high = PRODUCT_AND(0.28853900817779268, r, -0.36067376022224085), low = PRODUCT_AND(0.48089834696298783, r, -0.72134752044448170);
	log = PRODUCT_AND(1.4426950408889634, r, log);
	log = PRODUCT_AND(high, square * square, PRODUCT_AND(low, square, log));
	double to = log * y;
	if (!(to > -126 && to < 127)) return to < 0 ? 0 : 1e30f;
	double near = to + 0x1.8p47;
	u64 which;
	memcpy(&which, &near, 8);
	r = to - (near - 0x1.8p47);
	u64 scale = roots[which % 32] + (which << 47);
	double by;
	memcpy(&by, &scale, 8);
	square = r * r;
	low = PRODUCT_AND(0.69314718055994531, r, 1.0), high = PRODUCT_AND(0.055504108664821580, r, 0.24022650695910071);
	return PRODUCT_AND(high, square, low) * by;
}

FEW static void tones_work(void) {
	static float light[TONES][3];
	float least = 1e30f, most = 0, all = 0;
	for (int i = 0; i < TONES; i++) {
		const u8 *in = from + 8 * i;
		float by = 1 << (in[6] & 7);
		for (int c = 0; c < 3; c++) light[i][c] = (in[2 * c] | in[2 * c + 1] << 8) * by / 65535.0f;
		float is = 0.2126f * light[i][0] + 0.7152f * light[i][1] + 0.0722f * light[i][2];
		least = is < least ? is : least, most = is > most ? is : most, all += is;
	}
	float middle = all / TONES;
	for (int i = 0; i < TONES; i++) {
		float is = 0.2126f * light[i][0] + 0.7152f * light[i][1] + 0.0722f * light[i][2] + 1e-6f;
		float less = power(is / middle, 0.8f), by = less / (1 + less) / is;
		for (int c = 0; c < 3; c++) {
			float it = light[i][c] * by;
			it = it > 0.0031308f ? 1.055f * power(it, 1 / 2.4f) - 0.055f : 12.92f * it;
			it = it > 1 ? 1 : it;
			to[4 * i + c] = (int)(it * 255 + 0.5f);
		}
		to[4 * i + 3] = 255;
	}
}

static u64 tones_say(void) { return sum(to, TONES * 4); }

/* calls: how far a point is from a tree of shapes, in double precision and by small functions called through pointers, as
   a ray tracer without vectors has it. */
struct point {
	double x, y, z;
};
struct shape {
	double (*far)(const struct shape *, struct point);
	const struct shape *a, *b;
	struct point at;
	double size;
};
static struct shape shapes[63];
static double total;

FEW static struct point minus(struct point a, struct point b) { return (struct point){a.x - b.x, a.y - b.y, a.z - b.z}; }
FEW static double long_is(struct point a) { return __builtin_sqrt(a.x * a.x + a.y * a.y + a.z * a.z); }
FEW static double least(double a, double b) { return a < b ? a : b; }
FEW static double most(double a, double b) { return a > b ? a : b; }
FEW static double wave(double x) { /* near a sine: x is taken into -1 to 1 */
	x -= 2 * (double)(s64)(x * 0.5 + (x < 0 ? -0.5 : 0.5));
	return x * (1 - __builtin_fabs(x)) * 4;
}
static double ball(const struct shape *s, struct point p) { return long_is(minus(p, s->at)) - s->size; }
static double box(const struct shape *s, struct point p) {
	struct point d = minus(p, s->at);
	d.x = __builtin_fabs(d.x) - s->size, d.y = __builtin_fabs(d.y) - s->size, d.z = __builtin_fabs(d.z) - s->size;
	struct point out = {most(d.x, 0), most(d.y, 0), most(d.z, 0)};
	return long_is(out) + least(most(d.x, most(d.y, d.z)), 0);
}
static double both(const struct shape *s, struct point p) { return least(s->a->far(s->a, p), s->b->far(s->b, p)); }
static double without(const struct shape *s, struct point p) { return most(s->a->far(s->a, p), -s->b->far(s->b, p)); }
static double wavy(const struct shape *s, struct point p) {
	return s->a->far(s->a, p) + wave(p.x * 3) * wave(p.y * 3) * wave(p.z * 3) * 0.05;
}

static void calls_first(void) {
	state = 11;
	for (int i = 0; i < 63; i++) {
		struct shape *s = shapes + i;
		s->at = (struct point){(chance() % 400) / 100.0 - 2, (chance() % 400) / 100.0 - 2, (chance() % 400) / 100.0 + 2};
		s->size = (chance() % 50 + 10) / 100.0;
		s->a = shapes + (2 * i + 1) % 63, s->b = shapes + (2 * i + 2) % 63;
		s->far = i >= 31 ? (i % 2 ? ball : box) : i % 5 == 1 ? without : i % 5 == 3 ? wavy : both;
	}
}

static void calls_work(void) {
	total = 0;
	for (int ray = 0; ray < 128; ray++) {
		struct point to_ = {(ray % 16 - 8) / 16.0, (ray / 16 - 4) / 8.0, 1};
		double by = long_is(to_), t = 0;
		for (int step = 0; step < 24; step++) {
			struct point p = {to_.x * t / by, to_.y * t / by, to_.z * t / by};
			double far = shapes[0].far(shapes, p);
			if (far < 0.001 || t > 8) break;
			t += far * 0.7;
		}
		total += t;
	}
}
static u64 calls_say(void) { return sum(&total, sizeof total); }

/* far: keys looked for in a table of 512 MiB, a tenth of them in vain. */
#define PLACES (1ul << 25)
static u64 (*table)[2], hits;

static inline u64 place(u64 key) { return key * 0x9e3779b97f4a7c15 >> 39; }

static void far_first(void) {
	if (table) return;
	table = calloc(PLACES, sizeof *table);
	if (!table) exit(1);
	for (u64 key = 1; key < PLACES / 2; key++) {
		u64 at = place(key);
		while (table[at][0]) at = (at + 1) % PLACES;
		table[at][0] = key, table[at][1] = key * 7;
	}
}
static void far_work(void) {
	state = 77, hits = 0;
	for (int i = 0; i < 1 << 17; i++) {
		u64 key = 1 + chance() * 73ul % (PLACES / 9 * 5), at = place(key);
		while (table[at][0] && table[at][0] != key) at = (at + 1) % PLACES;
		hits += table[at][1];
	}
}
static u64 far_says(void) { return hits; }

/* atomics: counts at addresses that are no multiple of their size, within 16 bytes. ARM's CPUs before ARMv8.4 fault for
   these, and get plain additions. */
static u8 counts[64] __attribute__((aligned(64)));
#ifdef __aarch64__
static int is_atomic;
static void atomics_first(void) { is_atomic = HAS_USCAT; }
#define ADD(size, w, at, n) \
	if (is_atomic) { \
		size many = n; \
		__asm__ volatile(".arch_extension lse\n\tldaddal %" w "0, %" w "1, [%2]" : "+r"(many), "=&r"(old) : "r"(at) : "memory"); \
	} else { \
		memcpy(&old, at, sizeof old); \
		size more = old + n; \
		memcpy(at, &more, sizeof more); \
	}
#else
#define ADD(size, w, at, n) \
	old = n; \
	__asm__ volatile("lock xadd %0, %1" : "+r"(old), "+m"(*(size *)(at)) : : "memory");
static void atomics_first(void) {}
#endif
static u64 add_8(u8 *at) {
	u64 old;
	ADD(u64, "x", at, 1)
	return old;
}
static u32 add_4(u8 *at) {
	u32 old;
	ADD(u32, "w", at, 3)
	return old;
}
FEW static void atomics_work(void) {
	memset(counts, 0, sizeof counts);
	for (int i = 0; i < 100000; i++) add_4(counts + 22 + add_8(counts + 3) % 4);
}
static u64 atomics_say(void) { return sum(counts, sizeof counts); }

static const struct {
	const char *name;
	void (*first)(void), (*work)(void);
	int times; /* the work in a round, for some milliseconds */
	u64 (*says)(void), answer;
} all[] = {
	{"aes", aes_first, aes_work, 30, to_says, 0x5827fb71f839380c},
	{"sha1", bytes_first, sha1_work, 8, sha1_says, 0xd3c4558dd055f70c},
	{"dot-signed", bytes_first, dot_signed, 15, sums_say, 0x332afe59a0aa1379},
	{"dot-unsigned", bytes_first, dot_unsigned, 15, sums_say, 0xceccad61d2fe58df},
	{"dot-mixed", bytes_first, dot_mixed, 15, sums_say, 0x691615168d13a92e},
	{"network", bytes_first, network, 15, sums_say, 0x69114aeb2c8c3fd8},
	{"rows-four", rows_first, rows_four, 15, rows_say, 0x139655e80f6e4035},
	{"rows-six", rows_first, rows_six, 15, rows_say, 0x65dbb99cfe3b1931},
	{"rows-eight", rows_first, rows_eight, 15, rows_say, 0x37a46ddf2b8bca5b},
	{"layer", bytes_first, layer, 15, sums_say, 0xad20f832405b6067},
	{"matrix-bytes", bytes_first, matrix_work, 8, matrix_says, 0x20fe5d9136ffec2e},
	{"half", half_first, half_work, 100, half_says, SAME(0xf757844889b26f28, 0xdf7e9aa296f437e7)},
	{"pixels", pixels_first, pixels_work, 40, pixels_say, 0x7bc8eef7242f61bf},
	{"jpeg", jpeg_first, jpeg_work, 12, jpeg_says, 0x20151ddb0d1c21c2},
	{"png", png_first, png_work, 8, to_says, 0x854751da623ee3fa},
	{"video", video_first, video_work, 15, video_says, 0x4f35483b480faf44},
	{"ray", ray_first, ray_work, 2, ray_says, 0x77da5ab153a25803},
	{"estimates", estimates_first, estimates_work, 100, estimates_say, 0xde334f777fff02cc},
	{"tones", tones_first, tones_work, 6, tones_say, 0xf45f51903f19870e},
	{"calls", calls_first, calls_work, 12, calls_say, 0xcae8f56439da23ac},
	{"far", far_first, far_work, 8, far_says, 0x64dbc0da787},
	{"atomics", atomics_first, atomics_work, 15, atomics_say, 0x7c6e54475da0bf8b},
};

static double now(void) {
	struct timespec t;
	clock_gettime(CLOCK_MONOTONIC, &t);
	return t.tv_sec * 1e9 + t.tv_nsec;
}

int main(int count, char **arguments) {
	int timed = count > 1 && !strcmp(arguments[1], "time"), rounds = 0, wrong = 0;
	if (count > 1 && !timed)
		for (const char *digit = arguments[1]; *digit; digit++) rounds = rounds * 10 + *digit - '0';
	if (!rounds) rounds = 1;
	for (size_t i = 0; i < sizeof all / sizeof *all; i++) {
		int wanted = count <= 2;
		for (int n = 2; n < count; n++) wanted |= !strcmp(arguments[n], all[i].name);
		if (!wanted) continue;
		all[i].first();
		double least = 1e18, begin = now();
		for (int round = 0; timed ? round < 3 || now() - begin < 5e8 : round < rounds; round++) {
			double before = now();
			for (int n = 0; n < all[i].times; n++) all[i].work();
			double took = now() - before;
			if (took < least) least = took;
		}
		u64 says = all[i].says();
		if (says == all[i].answer) printf("%s: right", all[i].name);
		else printf("%s: %016llx is wrong", all[i].name, (unsigned long long)says), wrong = 1;
		if (timed) printf(", %.0f ns", least);
		printf("\n");
	}
	return wrong;
}
