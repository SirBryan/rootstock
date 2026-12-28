// C++ for `cargo xtask programs`: exceptions through many frames, with destructors on the way. Unwinding reads return
// addresses from the stack, which are signed in the signed build, and goes on at places that no call leads to.
#include <algorithm>
#include <any>
#include <coroutine>
#include <cstdint>
#include <cstdio>
#include <cstdlib>
#include <exception>
#include <functional>
#include <map>
#include <memory>
#include <stdexcept>
#include <string>
#include <vector>

static int alive, ended;

struct Counted {
	int n;
	explicit Counted(int n) : n(n) { alive++; }
	Counted(const Counted &other) : n(other.n) { alive++; }
	~Counted() {
		alive--;
		ended++;
	}
};

struct Own : std::runtime_error {
	std::vector<int> way;
	explicit Own(int n) : std::runtime_error("own"), way(n, n) {}
};

struct Shape {
	virtual ~Shape() = default;
	virtual double area(int depth) const = 0;
	virtual const char *name() const { return "shape"; }
};
struct Named {
	virtual ~Named() = default;
	virtual std::string say() const = 0;
};

struct Square : Shape, virtual Named {
	double side;
	explicit Square(double side) : side(side) {}
	double area(int depth) const override {
		if (depth == 0) throw std::out_of_range("square " + std::to_string((int)side));
		Counted here(depth);
		return area(depth - 1) + side * side;
	}
	std::string say() const override { return "square"; }
};

struct Circle : Shape, virtual Named {
	double area(int depth) const override {
		Counted here(depth);
		try {
			if (depth == 0) throw 42;
			return area(depth - 1);
		} catch (const std::exception &) {
			return -1;
		}
	}
	const char *name() const override { return "circle"; }
	std::string say() const override { return "circle"; }
};

[[gnu::noinline]] static int down(int depth, const std::function<int()> &last) {
	Counted here(depth);
	std::string text(depth % 40, 'x');
	if (depth == 0) return last();
	int below = down(depth - 1, last);
	return below + (int)text.size() + here.n;
}

// Each level catches what comes from below, and throws it on or something else around it.
[[gnu::noinline]] static int again(int depth) {
	try {
		if (depth == 0) throw Own(5);
		return again(depth - 1);
	} catch (Own &e) {
		e.way.push_back(depth);
		if (depth % 3 == 0) throw;
		std::throw_with_nested(std::logic_error("level " + std::to_string(depth)));
	}
}

static int levels(const std::exception &e) {
	try {
		std::rethrow_if_nested(e);
	} catch (const std::exception &inner) {
		return 1 + levels(inner);
	}
	return 1;
}

struct Squares {
	struct promise_type {
		int value = 0;
		std::exception_ptr thrown;
		Squares get_return_object() {
			return {std::coroutine_handle<promise_type>::from_promise(*this)};
		}
		std::suspend_always initial_suspend() noexcept { return {}; }
		std::suspend_always final_suspend() noexcept { return {}; }
		std::suspend_always yield_value(int n) {
			value = n;
			return {};
		}
		void return_void() {}
		void unhandled_exception() { thrown = std::current_exception(); }
	};
	std::coroutine_handle<promise_type> handle;
};
static Squares squares(int n) {
	Counted here(n);
	for (int i = 0; i < n; i++) co_yield i * i;
	throw Own(n);
}

static void frames() {
	long total = 0;
	int caught = 0;
	for (int round = 0; round < 2000; round++) {
		try {
			total += down(round % 60, [&]() -> int {
				if (round % 2) throw Own(round % 7);
				return 1;
			});
		} catch (const Own &e) {
			caught++;
			total += e.way.size();
		}
		std::vector<std::unique_ptr<Shape>> shapes;
		shapes.push_back(std::make_unique<Square>(round));
		shapes.push_back(std::make_unique<Circle>());
		for (auto &shape : shapes) {
			try {
				total += (long)shape->area(round % 20);
			} catch (const std::out_of_range &e) {
				total += std::string(e.what()).size();
				caught++;
			} catch (int n) {
				total += n;
				caught++;
			}
		}
		Shape *one = shapes[round % 2].get();
		if (auto *named = dynamic_cast<Named *>(one)) total += named->say().size();
		total += one->name()[0];
	}
	printf("%ld, %d caught, %d alive, %d ended\n", total, caught, alive, ended);
}

static void others() {
	for (int depth = 0; depth < 12; depth++) {
		try {
			again(depth);
		} catch (const std::exception &e) {
			printf("%s %d\n", e.what(), levels(e));
		}
	}

	double (Shape::*member)(int) const = &Shape::area;
	Circle circle;
	try {
		(circle.*member)(3);
	} catch (int n) {
		printf("by a member's pointer %d\n", n);
	}

	std::vector<int> numbers(5000);
	uint32_t state = 1;
	for (auto &n : numbers) n = (state = state * 1103515245 + 12345) >> 8 & 0xffff;
	int asked = 0;
	try {
		std::sort(numbers.begin(), numbers.end(), [&](int a, int b) {
			if (++asked == 30000) throw a;
			return a < b;
		});
	} catch (int) {
		puts("out of a sort");
	}
	std::stable_sort(numbers.begin(), numbers.end(), std::greater<>());
	printf("%d to %d\n", numbers.front(), numbers.back());

	Squares some = squares(4);
	int sum = 0;
	while (some.handle.resume(), !some.handle.done()) sum += some.handle.promise().value;
	try {
		std::rethrow_exception(some.handle.promise().thrown);
	} catch (const Own &e) {
		printf("%d from a coroutine, then %zu\n", sum, e.way.size());
	}
	some.handle.destroy();

	try {
		std::any_cast<int>(std::any(std::string("x")));
	} catch (const std::bad_any_cast &) {
		puts("not a number");
	}
}

[[gnu::noinline]] static void may_throw(int n) {
	if (n) throw n;
}
static void never_throws(int n) noexcept { may_throw(n); }

int main(int argc, char **) {
	frames();
	others();
	std::set_terminate([] {
		puts("the end");
		fflush(stdout);
		_Exit(3);
	});
	never_throws(argc);
}
