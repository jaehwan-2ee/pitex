import Foundation

extension String {
    /// The name or path as a volume that folds case compares it: two are one name
    /// there when these are equal. APFS decomposes a name and applies Unicode's full
    /// case folding (`CaseFolding.txt`, status C and F), so `ß` is `ss`, `ﬁ` is `fi`,
    /// `ς` is `σ` and `µ` is `μ`, all of which `lowercased()` keeps apart.
    /// `==` and hashing take NFC and NFD for one, so the form itself is left alone.
    public var foldedFileName: String {
        if utf8.allSatisfy({ $0 < 0x80 }) { return lowercased() }
        guard unicodeScalars.contains(where: \.properties.changesWhenCaseFolded) else { return self }
        // An iota below a letter becomes a letter of its own: only there the order of the marks matters.
        let hasIotaBelow = unicodeScalars.contains { $0.value == 0x345 || (0x1F80...0x1FFC).contains($0.value) }
        var folded = String.UnicodeScalarView()
        for scalar in (hasIotaBelow ? decomposedStringWithCanonicalMapping : self).unicodeScalars {
            // False for what has no case, for `ı`, and for the capitals Cherokee folds to.
            guard scalar.properties.changesWhenCaseFolded else {
                folded.append(scalar)
                continue
            }
            // Swift has no folding of its own: through the capitals, which spell `ß` and `ﬁ` out.
            for capital in scalar.properties.lowercaseMapping.uppercased().unicodeScalars {
                if capital.properties.changesWhenCaseFolded {
                    folded.append(contentsOf: capital.properties.lowercaseMapping.unicodeScalars)
                } else {
                    folded.append(capital)
                }
            }
        }
        return String(folded)
    }
}
