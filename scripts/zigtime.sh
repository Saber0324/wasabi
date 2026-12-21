mkdir -p /tmp/w && cd /tmp/w
cat >main.zig <<'EOF'
const std = @import("std");
pub fn main() void { std.debug.print("hi", .{}); }
EOF
build() {
  start=$(date +%s)
  zig build-exe main.zig -O ReleaseSmall -femit-bin=app --cache-dir /tmp/c --global-cache-dir /tmp/g
  echo "exit $?, $(($(date +%s) - start)) s"
}
echo "cold cache:"
build
sed -i 's/hi/ho/' main.zig
echo "warm cache, changed source:"
build
du -sh /tmp/c /tmp/g
