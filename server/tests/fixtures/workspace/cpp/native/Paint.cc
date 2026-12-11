#define SKIKO_EXPORT extern "C"

SKIKO_EXPORT void* org_p_Paint__1nMake() {
    return nullptr;
}

namespace a { extern "C" { int f() noexcept { return 1; } } }
auto g() -> int { return 2; }
struct S { void h() const & { } };

static int helper() {
    return 0;
}
