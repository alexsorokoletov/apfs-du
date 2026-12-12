# Copy of Formula/chonkmap.rb in the tap alexsorokoletov/homebrew-tap. It installs the prebuilt
# binary of a GitHub release. For a new release, set the version in url and the sha256 of the asset:
#   curl -sL <url> | shasum -a 256
class Chonkmap < Formula
  desc "Disk map for coding agents: bytes a delete really frees on APFS"
  homepage "https://github.com/alexsorokoletov/chonkmap"
  url "https://github.com/alexsorokoletov/chonkmap/releases/download/v0.2.0/chonkmap-v0.2.0-aarch64-apple-darwin.tar.gz"
  sha256 "9656f09dcc7111a4cf009468f8165e9a14dc17c4230471530607e54159be483e"
  license "MIT"

  depends_on arch: :arm64
  depends_on :macos

  def install
    bin.install "chonkmap"
    bin.install_symlink "chonkmap" => "apfs-du" # the old name still works
    pkgshare.install "SKILL.md"
  end

  test do
    assert_match "chonkmap #{version}", shell_output("#{bin}/chonkmap --version")
    (testpath/"d/sub").mkpath
    (testpath/"d/sub/a.bin").write "x" * 2_000_000
    out = JSON.parse(shell_output("#{bin}/chonkmap scan #{testpath}/d --json --threads 1 --background"))
    assert_equal 2_000_000, out["root"]["logical"]
    assert_equal 1, out["root"]["files"]
  end
end
