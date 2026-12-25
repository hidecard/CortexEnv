# Homebrew formula template for CortexEnv on macOS (Phase 28, TODO 408).
#
# TEMPLATE: fill in the release tarball URL and SHA-256 after a macOS
# release build (`packaging/linux/build-tarball.sh --os macos`), then
# copy into a tap repository as Formula/cortexenv.rb. Not tested with
# a real `brew install` in the dev VM (no Homebrew there).
class Cortexenv < Formula
  desc "Sandbox engine for AI-generated code execution (Wasmtime + Axum)"
  homepage "https://github.com/hidecard/CortexEnv"
  url "https://github.com/hidecard/CortexEnv/releases/download/v0.1.0/cortexenv-0.1.0-macos-arm64.tar.gz"
  sha256 "0000000000000000000000000000000000000000000000000000000000000000"
  license "MIT"
  version "0.1.0"

  def install
    bin.install Dir["bin/*"]
    doc.install "README.md", "LICENSE"
  end

  test do
    assert_match "cortexenv", shell_output("#{bin}/cortexenv --help")
  end
end
