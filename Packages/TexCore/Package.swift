// swift-tools-version: 6.0

import PackageDescription

let package = Package(
    name: "TexCore",
    platforms: [
        .macOS(.v15)
    ],
    products: [
        .library(name: "TexDomain", targets: ["TexDomain"]),
        .library(name: "ProjectCore", targets: ["ProjectCore"]),
        .library(name: "DocumentSessionCore", targets: ["DocumentSessionCore"]),
        .library(name: "LanguageCore", targets: ["LanguageCore"]),
        .library(name: "BuildCore", targets: ["BuildCore"]),
        .library(name: "SyncTeXCore", targets: ["SyncTeXCore"]),
        .library(name: "GitCore", targets: ["GitCore"]),
        .library(name: "RemoteCore", targets: ["RemoteCore"])
    ],
    targets: [
        .target(name: "TexDomain"),
        .target(name: "ProjectCore", dependencies: ["TexDomain"]),
        .target(
            name: "DocumentSessionCore",
            dependencies: ["TexDomain", "ProjectCore"]
        ),
        .target(name: "LanguageCore", dependencies: ["TexDomain"]),
        .target(
            name: "BuildCore",
            dependencies: ["TexDomain", "ProjectCore"]
        ),
        .target(
            name: "CSyncTeX",
            exclude: ["upstream/LICENSE"],
            cSettings: [
                .define("SYNCTEX_USE_LOCAL_HEADER"),
                .headerSearchPath("."),
                .headerSearchPath("upstream")
            ],
            linkerSettings: [.linkedLibrary("z")]
        ),
        .target(
            name: "SyncTeXCore",
            dependencies: ["TexDomain", "ProjectCore", "CSyncTeX"]
        ),
        .target(name: "GitCore"),
        .target(name: "RemoteCore", dependencies: ["BuildCore", "TexDomain"]),
        .testTarget(
            name: "TexCoreTests",
            dependencies: [
                "TexDomain",
                "ProjectCore",
                "DocumentSessionCore",
                "LanguageCore",
                "BuildCore",
                "SyncTeXCore",
                "GitCore",
                "RemoteCore"
            ]
        )
    ],
    swiftLanguageModes: [.v6]
)
