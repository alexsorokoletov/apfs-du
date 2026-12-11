# Draft formula for the tap alexsorokoletov/homebrew-tap (Formula/apfs-du.rb).
# After the tag vX.Y.Z is pushed: set url to the tarball of the tag and sha256 to
#   curl -sL https://github.com/alexsorokoletov/apfs-du/archive/refs/tags/vX.Y.Z.tar.gz | shasum -a 256
class ApfsDu < Formula
  desc "Read-only APFS disk usage analyzer: bytes that come back when a path is deleted"
  homepage "https://github.com/alexsorokoletov/apfs-du"
  url "https://github.com/alexsorokoletov/apfs-du/archive/refs/tags/v0.1.0.tar.gz"
  sha256 "0000000000000000000000000000000000000000000000000000000000000000"
  license "MIT"
  head "https://github.com/alexsorokoletov/apfs-du.git", branch: "main"

  depends_on "rust" => :build
  depends_on arch: :arm64
  depends_on :macos

  def install
    system "cargo", "install", *std_cargo_args
  end

  test do
    assert_match "apfs-du #{version}", shell_output("#{bin}/apfs-du --version")
    (testpath/"d/sub").mkpath
    (testpath/"d/sub/a.bin").write "x" * 2_000_000
    out = JSON.parse(shell_output("#{bin}/apfs-du scan #{testpath}/d --json --threads 1 --background"))
    assert_equal 2_000_000, out["root"]["logical"]
    assert_equal 1, out["root"]["files"]
  end
end
