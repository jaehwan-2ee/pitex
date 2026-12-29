import BuildFeature
import Foundation
import XCTest

/// Live command substitution must produce shell-safe words for hostile
/// filenames and collapse already-quoted placeholders instead of nesting.
final class BuildCommandPlaceholdersTests: XCTestCase {

    func testTectonicLiveTemplateWithPlainNames() {
        XCTAssertEqual(
            BuildCommandPlaceholders.expand(
                "tectonic --synctex --outdir {outdir} {file}",
                file: "manuscript/main.tex",
                filename: "manuscript/main",
                outdir: ".pitex-live/manuscript/main"
            ),
            "tectonic --synctex --outdir '.pitex-live/manuscript/main' 'manuscript/main.tex'"
        )
    }

    func testSpacesAndApostrophesAreShellSafe() {
        let command = BuildCommandPlaceholders.expand(
            "latexmk -outdir={outdir} {file}",
            file: "it's main/rough draft.tex",
            filename: "it's main/rough draft",
            outdir: ".pitex-live/it's main/rough draft"
        )
        // A POSIX single-quoted word per placeholder, apostrophes escaped
        // as '\'' — the shell sees exactly one argument each.
        XCTAssertEqual(
            command,
            "latexmk -outdir='.pitex-live/it'\\''s main/rough draft' 'it'\\''s main/rough draft.tex'"
        )
    }

    func testQuotedPlaceholdersCollapseInsteadOfNesting() {
        XCTAssertEqual(
            BuildCommandPlaceholders.expand(
                "run \"{file}\" '{outdir}' \"{filename}\"",
                file: "a b.tex", filename: "a b", outdir: "o dir"
            ),
            "run 'a b.tex' 'o dir' 'a b'"
        )
    }

    func testRepeatedPlaceholdersAllExpand() {
        XCTAssertEqual(
            BuildCommandPlaceholders.expand(
                "{file} {file} {outdir}",
                file: "m.tex", filename: "m", outdir: "o"
            ),
            "'m.tex' 'm.tex' 'o'"
        )
    }

    func testTemplateWithoutPlaceholdersIsUnchanged() {
        XCTAssertEqual(
            BuildCommandPlaceholders.expand("latexmk -pdf main.tex", file: "x", filename: "y", outdir: "z"),
            "latexmk -pdf main.tex"
        )
    }

    func testValuesContainingPlaceholderTextAreDataNotInput() {
        // A filename literally carrying `{outdir}`/`{filename}` must not
        // be rewritten — only the template's tokens expand.
        XCTAssertEqual(
            BuildCommandPlaceholders.expand(
                "{file} {outdir}",
                file: "my {outdir} notes.tex",
                filename: "x",
                outdir: "out {file} dir"
            ),
            "'my {outdir} notes.tex' 'out {file} dir'"
        )
    }

    /// Manual mode: {file}/{filename} emit verbatim (compat), {outdir}
    /// stays quoted, a user-quoted "{file}" keeps its quotes, and the
    /// template is still scanned in one pass — placeholder text inside
    /// a substituted value is data, never input.
    func testManualModeKeepsRawFileNamesAndUserQuotes() {
        XCTAssertEqual(
            BuildCommandPlaceholders.expand(
                "xelatex -synctex=1 \"{file}\" -output-directory={outdir} {filename}",
                file: "dir/{outdir} main.tex", filename: "dir/{outdir} main",
                outdir: "out dir", quotePaths: false
            ),
            "xelatex -synctex=1 \"dir/{outdir} main.tex\" -output-directory='out dir' dir/{outdir} main"
        )
    }

    /// The expanded words are fed to a real POSIX shell — each placeholder
    /// value must arrive as exactly one argv entry, quotes and literal
    /// braces intact.
    func testExpandedWordsAreSingleShellArguments() throws {
        guard FileManager.default.isExecutableFile(atPath: "/bin/sh") else {
            throw XCTSkip("no /bin/sh on this host")
        }
        let expanded = BuildCommandPlaceholders.expand(
            "{outdir} {file}",
            file: "it's {outdir} draft.tex",
            filename: "x",
            outdir: "o dir/{file}"
        )
        let process = Process()
        process.executableURL = URL(fileURLWithPath: "/bin/sh")
        process.arguments = ["-c", "set -- \(expanded); for a in \"$@\"; do printf '%s\\n' \"$a\"; done"]
        let pipe = Pipe()
        process.standardOutput = pipe
        try process.run()
        process.waitUntilExit()
        let output = String(decoding: pipe.fileHandleForReading.readDataToEndOfFile(), as: UTF8.self)
        XCTAssertEqual(process.terminationStatus, 0)
        XCTAssertEqual(output, "o dir/{file}\nit's {outdir} draft.tex\n")
    }

    /// R6M-85: a stray quote immediately between two placeholders must never
    /// trap with an inverted range when collapsing surrounding quotes.
    func testStrayQuoteAdjacentToPlaceholdersDoesNotTrap() {
        XCTAssertEqual(
            BuildCommandPlaceholders.expand(
                "cp \"{outdir}\"{filename}\" out",
                file: "a.tex", filename: "a", outdir: "out dir"
            ),
            "cp 'out dir''a'\" out"
        )
        XCTAssertEqual(
            BuildCommandPlaceholders.expand(
                "\"{outdir}\"{outdir}\"",
                file: "a.tex", filename: "a", outdir: "out dir"
            ),
            "'out dir''out dir'\""
        )
    }

    /// R6M-49: quoting the stock tectonic preset preserves spaces, `&`, `;`
    /// and parentheses as a single shell argument.
    func testTectonicPresetQuotedPreservesShellMetacharacters() throws {
        guard FileManager.default.isExecutableFile(atPath: "/bin/sh") else {
            throw XCTSkip("no /bin/sh on this host")
        }
        for name in ["My Thesis/main.tex", "R&D report.tex", "paper (draft).tex"] {
            let expanded = BuildCommandPlaceholders.expand(
                "tectonic --synctex {file}",
                file: name, filename: (name as NSString).deletingPathExtension, outdir: ".",
                quotePaths: true
            )
            let suffix = String(expanded.dropFirst("tectonic ".count))
            let process = Process()
            process.executableURL = URL(fileURLWithPath: "/bin/sh")
            process.arguments = ["-c", "set -- \(suffix); printf '%s\\n' \"$#\" \"$1\" \"$2\""]
            let pipe = Pipe()
            process.standardOutput = pipe
            try process.run()
            process.waitUntilExit()
            let output = String(decoding: pipe.fileHandleForReading.readDataToEndOfFile(), as: UTF8.self)
            XCTAssertEqual(process.terminationStatus, 0, name)
            XCTAssertEqual(output, "2\n--synctex\n\(name)\n", name)
        }
    }

    /// The words /bin/sh makes of `template` expanded.
    private func words(_ template: String, file: String = "a b.tex", outdir: String, quotePaths: Bool = false) throws -> [String] {
        let expanded = BuildCommandPlaceholders.expand(
            template, file: file, filename: (file as NSString).deletingPathExtension, outdir: outdir, quotePaths: quotePaths)
        let process = Process()
        process.executableURL = URL(fileURLWithPath: "/bin/sh")
        process.arguments = ["-c", "set -- \(expanded); for a in \"$@\"; do printf '%s\\0' \"$a\"; done"]
        let pipe = Pipe()
        process.standardOutput = pipe
        try process.run()
        let output = pipe.fileHandleForReading.readDataToEndOfFile()
        process.waitUntilExit()
        XCTAssertEqual(process.terminationStatus, 0, expanded)
        return output.split(separator: 0, omittingEmptySubsequences: false).dropLast().map { String(decoding: $0, as: UTF8.self) }
    }

    /// R18M-13: a placeholder inside a longer quoted word stays part of that
    /// word: the value's own quotes never reach the command.
    func testPlaceholdersInsideAQuotedWordKeepItOneWord() throws {
        for outdir in [".pitex-live", "o dir/it's $HOME `x` \"q\"", "{file} 논문"] {
            for (template, expected) in [
                ("\"{outdir}/main.pdf\"", ["\(outdir)/main.pdf"]),
                ("'{outdir}/main.pdf'", ["\(outdir)/main.pdf"]),
                ("\"./{outdir}\" x", ["./\(outdir)", "x"]),
                ("\"{outdir}{outdir}\"", [outdir + outdir]),
                ("\"it's {outdir}/a\" '\"{outdir}'", ["it's \(outdir)/a", "\"\(outdir)"]),
                ("\"\\\"{outdir}/a\"", ["\"\(outdir)/a"]),
                ("\\\"{outdir}", ["\"\(outdir)"]),
                ("\"a\"{outdir}\"b\"", ["a\(outdir)b"]),
                ("'\\'{outdir}", ["\\\(outdir)"]),
                ("\"$(printf %s {outdir}/a)/b\"", ["\(outdir)/a/b"]),
                ("\"$(printf %s \"{outdir}/a\")/{outdir}\"", ["\(outdir)/a/\(outdir)"]),
                ("\"`printf %s {outdir}`/b\"", ["\(outdir)/b"]),
                // A quote with a combining mark after it is still a quote.
                ("\"\u{0301}{outdir}/a\"", ["\u{0301}\(outdir)/a"]),
            ] {
                // Backslashes and backquotes inside `…` belong to the outer shell first,
                // and macOS's bash 3.2 misreads some quotes inside "$(…)".
                if template.contains("`") || template.contains("$("), outdir.contains("`") { continue }
                XCTAssertEqual(try words(template, outdir: outdir), expected, template)
            }
            XCTAssertEqual(try words("\"{file}.bak\" '{outdir}/{filename}.pdf'", file: "it's.tex", outdir: outdir, quotePaths: true),
                           ["it's.tex.bak", "\(outdir)/it's.pdf"])
        }
        // Manual {file} stays as it was, in quotes or not.
        XCTAssertEqual(try words("\"{file}.bak\" \"{filename}\"", outdir: "o"), ["a b.tex.bak", "a b"])
    }

    /// R18M-13: a command line in double quotes for another shell needs the
    /// value quoted for that shell, as before.
    func testCommandStringsKeepTheValuesOwnQuotes() throws {
        for command in ["sh -c", "/bin/bash -lc", "eval", "script -qec", "nix-shell --run", "nix develop --command"] {
            XCTAssertEqual(
                BuildCommandPlaceholders.expand("\(command) \"latexmk -outdir={outdir} {file}\" && ls \"{outdir}/x\"",
                                                file: "a b.tex", filename: "a b", outdir: "o dir"),
                "\(command) \"latexmk -outdir='o dir' 'a b.tex'\" && ls \"\"'o dir'\"/x\"")
        }
        XCTAssertEqual(try words("$(sh -c \"printf '%s|' {outdir}/a\")", outdir: "o"), ["o/a|"])
        XCTAssertEqual(
            BuildCommandPlaceholders.expand("latexmk -pdflatex=\"pdflatex -output-directory={outdir} %S\"", file: "a", filename: "a", outdir: "o d"),
            "latexmk -pdflatex=\"pdflatex -output-directory='o d' %S\"")
        // -c of another program is an ordinary option.
        XCTAssertEqual(BuildCommandPlaceholders.expand("cc -c \"{outdir}/x\"", file: "a", filename: "a", outdir: "o"), "cc -c \"\"'o'\"/x\"")
    }

    /// R19M-21 (#327 regression + #328 nested-shell parity): every nested-shell
    /// template and adversarial filename must deliver each path as one literal
    /// argument across real `/bin/sh` and `/bin/bash` with zero command execution.
    func testR19M21CommandStringsPreventInjectionAcrossShellLayers() throws {
        func runShell(_ shell: String, command: String, in folder: URL) throws -> [String] {
            let process = Process()
            let output = Pipe()
            let err = Pipe()
            process.executableURL = URL(fileURLWithPath: shell)
            process.arguments = ["-c", command]
            process.currentDirectoryURL = folder
            process.standardOutput = output
            process.standardError = err
            try process.run()
            let outData = output.fileHandleForReading.readDataToEndOfFile()
            let errData = err.fileHandleForReading.readDataToEndOfFile()
            process.waitUntilExit()
            let stderrText = String(decoding: errData, as: UTF8.self)
            XCTAssertEqual(process.terminationStatus, 0, "\(shell) failed (\(command)): \(stderrText)")
            XCTAssertTrue(stderrText.isEmpty, "\(shell) stderr (\(command)): \(stderrText)")
            let entries = try FileManager.default.contentsOfDirectory(atPath: folder.path)
            XCTAssertTrue(entries.isEmpty, "filename executed as command (\(command)): \(entries)")
            return String(decoding: outData, as: UTF8.self)
                .split(separator: "\n", omittingEmptySubsequences: false)
                .dropLast()
                .map(String.init)
        }

        let folder = FileManager.default.temporaryDirectory
            .appendingPathComponent("pitex-r19m21-\(UUID().uuidString)", isDirectory: true)
        try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: folder) }

        let shells = ["/bin/sh", "/bin/bash"].filter { FileManager.default.isExecutableFile(atPath: $0) }
        let names = [
            "main", "my paper", "it's", "a $HOME", "a `touch ran`", "a $(touch ran)",
            "say \"hi\"", "a; touch ran; b", "a'; touch ran; '", "a\"; touch ran; \"",
            "a'\"'; touch ran; '\"'", "a\\", "a\\' b", "a & b | c > ran", "(논문) [1] *", "'\\''",
        ]
        let templates = [
            #"SHELL -c "printf %s\\\\n {outdir} {file}""#,
            #"SHELL -c 'printf %s\\n {outdir} {file}'"#,
            #"SHELL -c 'printf "%s\n" "{outdir}" "{file}"'"#,
            #"SHELL -c 'printf "%s\n" '\''{outdir}'\'' '"'"'{file}'"'"''"#,
            #"SHELL -c "printf '%s\n' '{outdir}' '{file}'""#,
            #"SHELL -c "printf '%s\n' \"{outdir}\" \"{file}\"""#,
            #""SHELL" -ec 'printf "%s\n" {outdir} {file}'"#,
            #"'SHELL' -ec "printf '%s\n' {outdir} {file}""#,
            #"env A=1 "SHELL" -c "printf '%s\n' {outdir} {file}""#,
            #"true && A=1 "SHELL" -c "printf '%s\n' {outdir} {file}""#,
            #"SHELL -c 'SHELL -c "printf %s\\\\n {outdir} {file}"'"#,
            #"SHELL -c "SHELL -c 'printf \"%s\n\" {outdir} {file}'""#,
            #"SHELL -c "SHELL -c \"printf '%s\n' {outdir} \\\"{file}\\\"\"""#,
            #"eval 'printf "%s\n" {outdir} {file}'"#,
            #"eval "printf '%s\n' {outdir} {file}""#,
            #"SHELL -c 'printf "%s\n" "$(printf %s {outdir})" {file}'"#,
            #"SHELL -c 'printf "%s\n" "`printf %s {outdir}`" {file}'"#,
            #"SHELL -c "printf '%s\n' \"\$(printf %s {outdir})\" {file}""#,
            #"SHELL -c 'printf "%s\n" {outdir}'; printf '%s\n' "{file}""#,
            #"printf '%s\n' "$(printf %s "{outdir}")" "`printf %s {file}`""#,
            #"SHELL -c 'printf "%s\n" "$1" {file}' x {outdir}"#,
            #"SHELL -o errexit -c 'printf "%s\n" {outdir} {file}'"#,
        ]

        for shell in shells {
            for name in names {
                let file = "my dir/\(name).tex"
                let stem = "my dir/\(name)"
                let outdir = ".pitex-live/\(name)"
                for rawTemplate in templates {
                    let template = rawTemplate.replacingOccurrences(of: "SHELL", with: shell)
                    let command = BuildCommandPlaceholders.expand(template, file: file, filename: stem, outdir: outdir)
                    let got = try runShell(shell, command: command, in: folder)
                    XCTAssertEqual(got, [outdir, file], "\(shell) \(template)")
                }
            }
            // Specific Stage-3 adversarial cases: trailing backslash in single-quoted
            // and double-quoted command strings, unclosed apostrophe inside double-quoted
            // comment, and outer-shell `$(...)` / backtick inside double-quoted command string.
            let injected = "my paper; touch ran.tex"
            for template in [
                #"\#(shell) -c 'printf "" >/dev/null \' ; printf '%s\n' {file}"#,
                #"\#(shell) -c "printf '' >/dev/null \\" ; printf '%s\n' {file}"#,
                #"\#(shell) -c "echo # it's" >/dev/null && printf '%s\n' {file}"#,
            ] {
                let command = BuildCommandPlaceholders.expand(template, file: injected, filename: "my paper; touch ran", outdir: "out")
                let got = try runShell(shell, command: command, in: folder)
                XCTAssertEqual(got, [injected], template)
            }
            for name in ["my paper", "it's", "a $HOME `b`"] {
                let file = "\(name).tex"
                let t1 = #"\#(shell) -c "printf '%s\n' $(printf '%s|' {file} | wc -l) '$(printf %s {file} | wc -c)' {outdir}""#
                let c1 = BuildCommandPlaceholders.expand(t1, file: file, filename: name, outdir: name)
                let got1 = try runShell(shell, command: c1, in: folder)
                XCTAssertEqual(got1.map { $0.trimmingCharacters(in: .whitespaces) }, ["0", "\(file.utf8.count)", name], t1)

                let t2 = #"\#(shell) -c "printf '%s\n' `printf %s {file} | wc -c` {outdir}""#
                let c2 = BuildCommandPlaceholders.expand(t2, file: file, filename: name, outdir: name)
                let got2 = try runShell(shell, command: c2, in: folder)
                XCTAssertEqual(got2.map { $0.trimmingCharacters(in: .whitespaces) }, ["\(file.utf8.count)", name], t2)
            }
        }
    }
}
