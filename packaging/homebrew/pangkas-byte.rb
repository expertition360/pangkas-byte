# Template cask. The Release workflow stamps the verified universal DMG SHA-256
# from SHA256SUMS.txt into the published pangkas-byte.rb release asset.
# Do not publish this file to a Homebrew tap until the SHA-256 digest is stamped.
cask "pangkas-byte" do
  version "0.1.0"
  sha256 "REPLACE_WITH_SHA256_FROM_SHA256SUMS_TXT"

  url "https://github.com/expertition360/pangkas-byte/releases/download/v#{version}/Pangkas-Byte_#{version}_universal.dmg"
  name "Pangkas Byte"
  desc "Local-only disk usage analyzer and safe cleanup utility"
  homepage "https://github.com/expertition360/pangkas-byte"

  app "Pangkas Byte.app"

  zap trash: [
    "~/Library/Application Support/com.expertition360.pangkasbyte",
    "~/Library/Caches/com.expertition360.pangkasbyte",
    "~/Library/Preferences/com.expertition360.pangkasbyte.plist",
    "~/Library/WebKit/com.expertition360.pangkasbyte",
    "~/Library/Application Support/dev.pangkasbyte.app",
    "~/Library/Caches/dev.pangkasbyte.app",
    "~/Library/Preferences/dev.pangkasbyte.app.plist",
    "~/Library/WebKit/dev.pangkasbyte.app",
  ]
end
