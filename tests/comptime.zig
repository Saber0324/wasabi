const std = @import("std");

fn fib(n: u64) u64 {
    return if (n < 2) n else fib(n - 1) + fib(n - 2);
}

pub fn main() void {
    @setEvalBranchQuota(10_000_000);
    const v = comptime fib(27);
    std.debug.print("{d}\n", .{v});
}
