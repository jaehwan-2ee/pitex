import Foundation
#if canImport(CommonCrypto)
import CommonCrypto
#endif

/// SHA-256 (FIPS 180-4) to compare local mirror files with the remote
/// `sha256sum`/`shasum -a 256` output, so it must match them bit for bit.
/// Apple platforms hash with the system's CommonCrypto, several times
/// faster than the portable code (CryptoKit would do too, but the target
/// graph keeps it out of this module). The portable code below is what
/// Linux runs, and stays compiled everywhere so tests can compare the two.
enum SHA256 {
    private static let k: [UInt32] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
        0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
        0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
        0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
        0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
        0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
        0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
    ]

    struct PortableHasher {
        private var h: [UInt32] = [0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a,
                                   0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19]
        private var buffer: [UInt8] = []
        private var totalBytes: UInt64 = 0
        private var w = [UInt32](repeating: 0, count: 64)

        init() {
            buffer.reserveCapacity(64)
        }

        mutating func update(_ data: Data) {
            data.withUnsafeBytes { raw in
                guard let base = raw.bindMemory(to: UInt8.self).baseAddress else { return }
                update(base, count: raw.count)
            }
        }

        mutating func update(_ bytes: UnsafePointer<UInt8>, count: Int) {
            guard count > 0 else { return }
            totalBytes &+= UInt64(count)
            var offset = 0
            if !buffer.isEmpty {
                let need = 64 - buffer.count
                let take = min(need, count)
                buffer.append(contentsOf: UnsafeBufferPointer(start: bytes, count: take))
                offset += take
                if buffer.count == 64 {
                    buffer.withUnsafeBufferPointer { compress($0.baseAddress!) }
                    buffer.removeAll(keepingCapacity: true)
                }
            }
            while count - offset >= 64 {
                compress(bytes + offset)
                offset += 64
            }
            if offset < count {
                buffer.append(contentsOf: UnsafeBufferPointer(start: bytes + offset, count: count - offset))
            }
        }

        mutating func finalize() -> String {
            let bitLength = totalBytes &* 8
            buffer.append(0x80)
            if buffer.count > 56 {
                while buffer.count < 64 { buffer.append(0) }
                buffer.withUnsafeBufferPointer { compress($0.baseAddress!) }
                buffer.removeAll(keepingCapacity: true)
            }
            while buffer.count < 56 { buffer.append(0) }
            for shift in stride(from: 56, through: 0, by: -8) {
                buffer.append(UInt8(truncatingIfNeeded: bitLength >> UInt64(shift)))
            }
            buffer.withUnsafeBufferPointer { compress($0.baseAddress!) }
            buffer.removeAll(keepingCapacity: false)
            return h.map { value in
                let digits = String(value, radix: 16)
                return String(repeating: "0", count: 8 - digits.count) + digits
            }.joined()
        }

        private mutating func compress(_ block: UnsafePointer<UInt8>) {
            @inline(__always) func rotr(_ x: UInt32, _ n: UInt32) -> UInt32 { (x >> n) | (x << (32 - n)) }
            for i in 0..<16 {
                let b = i * 4
                w[i] = UInt32(block[b]) << 24 | UInt32(block[b + 1]) << 16 | UInt32(block[b + 2]) << 8 | UInt32(block[b + 3])
            }
            for i in 16..<64 {
                let s0 = rotr(w[i - 15], 7) ^ rotr(w[i - 15], 18) ^ (w[i - 15] >> 3)
                let s1 = rotr(w[i - 2], 17) ^ rotr(w[i - 2], 19) ^ (w[i - 2] >> 10)
                w[i] = w[i - 16] &+ s0 &+ w[i - 7] &+ s1
            }
            var (a, b, c, d, e, f, g, hh) = (h[0], h[1], h[2], h[3], h[4], h[5], h[6], h[7])
            for i in 0..<64 {
                let s1 = rotr(e, 6) ^ rotr(e, 11) ^ rotr(e, 25)
                let ch = (e & f) ^ (~e & g)
                let t1 = hh &+ s1 &+ ch &+ SHA256.k[i] &+ w[i]
                let s0 = rotr(a, 2) ^ rotr(a, 13) ^ rotr(a, 22)
                let maj = (a & b) ^ (a & c) ^ (b & c)
                let t2 = s0 &+ maj
                hh = g; g = f; f = e; e = d &+ t1; d = c; c = b; b = a; a = t1 &+ t2
            }
            h[0] &+= a; h[1] &+= b; h[2] &+= c; h[3] &+= d
            h[4] &+= e; h[5] &+= f; h[6] &+= g; h[7] &+= hh
        }
    }

    #if canImport(CommonCrypto)
    struct Hasher {
        private var context = CC_SHA256_CTX()

        init() {
            CC_SHA256_Init(&context)
        }

        mutating func update(_ data: Data) {
            data.withUnsafeBytes { raw in
                guard let base = raw.bindMemory(to: UInt8.self).baseAddress else { return }
                update(base, count: raw.count)
            }
        }

        mutating func update(_ bytes: UnsafePointer<UInt8>, count: Int) {
            // CC_LONG is 32 bits.
            var offset = 0
            while offset < count {
                let take = min(count - offset, 1 << 30)
                CC_SHA256_Update(&context, bytes + offset, CC_LONG(take))
                offset += take
            }
        }

        mutating func finalize() -> String {
            var digest = [UInt8](repeating: 0, count: Int(CC_SHA256_DIGEST_LENGTH))
            CC_SHA256_Final(&digest, &context)
            return digest.map { ($0 < 16 ? "0" : "") + String($0, radix: 16) }.joined()
        }
    }
    #else
    typealias Hasher = PortableHasher
    #endif

    static func hex(_ data: Data) -> String {
        var hasher = Hasher()
        hasher.update(data)
        return hasher.finalize()
    }

    static func hex(ofFile url: URL) -> String? {
        guard let handle = try? FileHandle(forReadingFrom: url) else { return nil }
        defer { try? handle.close() }
        var hasher = Hasher()
        do {
            while let chunk = try handle.read(upToCount: 65_536), !chunk.isEmpty {
                hasher.update(chunk)
            }
        } catch {
            return nil
        }
        return hasher.finalize()
    }
}
