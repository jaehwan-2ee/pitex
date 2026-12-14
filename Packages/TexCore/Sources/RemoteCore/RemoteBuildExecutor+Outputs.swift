import BuildCore

extension RemoteBuildExecutor {
    /// `RemoteSync.place` renames each fetched output over the local file,
    /// so a new file at the output after a failed stage is the build's own.
    public nonisolated var writesOutputInPlace: Bool { false }
}
