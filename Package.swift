// swift-tools-version: 6.3
import PackageDescription

let frameworkRelease = "https://github.com/naviapps/software-licensing/releases/download/v0.1.0"

let nativeFramework: Target =
  if Context.environment["SDK_TOOLING_LOCAL_FRAMEWORKS"] == "1" {
    .binaryTarget(name: "CSoftwareLicensing", path: "Artifacts/CSoftwareLicensing.xcframework")
  } else {
    .binaryTarget(
      name: "CSoftwareLicensing",
      url: "\(frameworkRelease)/CSoftwareLicensing.xcframework.zip",
      checksum: "0f8579142462c0cbe6d4b5b1014779cc26cc55fc8084e549dc245846b75f9186")
  }

let package = Package(
  name: "SoftwareLicensing",
  platforms: [.macOS(.v26)],
  products: [
    .library(name: "SoftwareLicensing", targets: ["SoftwareLicensing"])
  ],
  targets: [
    nativeFramework,
    .target(name: "SoftwareLicensing", dependencies: ["CSoftwareLicensing"]),
    .testTarget(name: "SoftwareLicensingTests", dependencies: ["SoftwareLicensing"]),
  ]
)
