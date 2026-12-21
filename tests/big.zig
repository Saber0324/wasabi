const std = @import("std");

const Point = struct { x: i32, y: i32 };

fn lessThan(_: void, a: Point, b: Point) bool {
    return a.x < b.x;
}

pub fn main() !void {
    const alloc = std.heap.page_allocator;
    var list: std.ArrayList(Point) = .empty;
    defer list.deinit(alloc);
    var i: i32 = 10;
    while (i > 0) : (i -= 1) try list.append(alloc, .{ .x = i, .y = i * i });
    std.mem.sort(Point, list.items, {}, lessThan);
    for (list.items) |p| std.debug.print("({d}, {d})\n", .{ p.x, p.y });
}
