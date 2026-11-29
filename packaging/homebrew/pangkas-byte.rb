cask "pangkas-byte" do
  version "0.1.0"
  sha256 :no_check # Replace with the universal DMG SHA-256 from SHA256SUMS.txt on each release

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
  ]
end
