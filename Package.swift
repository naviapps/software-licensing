// swift-tools-version: 6.3
import PackageDescription

let package = Package(
  name: "SoftwareLicensing",
  platforms: [.macOS(.v26)],
  products: [
    .library(name: "SoftwareLicensing", targets: ["SoftwareLicensing"])
  ],
  targets: [
    .binaryTarget(name: "CSoftwareLicensing", path: "Artifacts/CSoftwareLicensing.xcframework"),
    .target(name: "SoftwareLicensing", dependencies: ["CSoftwareLicensing"]),
    .testTarget(name: "SoftwareLicensingTests", dependencies: ["SoftwareLicensing"]),
  ]
)
