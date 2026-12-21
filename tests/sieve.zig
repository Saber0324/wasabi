const std = @import("std");

pub fn main() void {
    const n = 5_000_000;
    const alloc = std.heap.page_allocator;
    const sieve = alloc.alloc(bool, n + 1) catch return;
    defer alloc.free(sieve);
    @memset(sieve, true);
    var count: usize = 0;
    var i: usize = 2;
    while (i <= n) : (i += 1) {
        if (!sieve[i]) continue;
        count += 1;
        var j = i * i;
        while (j <= n) : (j += i) sieve[j] = false;
    }
    std.debug.print("{d}\n", .{count});
}
