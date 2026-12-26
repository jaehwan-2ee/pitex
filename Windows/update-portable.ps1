# The running app has exited. Keep all moves on the installation volume.
function Install-PortableBundle([string] $Root, [string] $Bundle, [string] $Executable, [scriptblock] $Launch) {
    $ErrorActionPreference = 'Stop'
    $manifest = 'installed-files.txt'
    $files = @([IO.File]::ReadAllLines((Join-Path $Bundle $manifest)))
    if ($files -notcontains "bin/$Executable") { throw 'The update does not list the executable.' }
    $files += $manifest
    $old = Join-Path $Root $manifest
    $obsolete = @()
    if ([IO.File]::Exists($old)) {
        $obsolete = @([IO.File]::ReadAllLines($old) | Where-Object {
            $_ -and ($files -notcontains $_) -and ![IO.Path]::IsPathRooted($_) -and ($_ -split '[\\/]' -notcontains '..')
        })
    }

    $stage = Join-Path $Root ('.pitex-update-' + [guid]::NewGuid())
    $undo = [Collections.Stack]::new()
    function Move-BundleFile([string] $Source, [string] $Target) {
        [void][IO.Directory]::CreateDirectory([IO.Path]::GetDirectoryName($Target))
        [IO.File]::Move($Source, $Target)
        $undo.Push(@($Target, $Source))
    }

    try {
        foreach ($name in $files) {
            if (!$name -or [IO.Path]::IsPathRooted($name) -or ($name -split '[\\/]' -contains '..')) {
                throw "Invalid bundle path $name"
            }
            $target = Join-Path $stage "new/$name"
            [void][IO.Directory]::CreateDirectory([IO.Path]::GetDirectoryName($target))
            [IO.File]::Copy((Join-Path $Bundle $name), $target)
        }
        foreach ($name in $files) {
            $target = Join-Path $Root $name
            if ([IO.File]::Exists($target)) {
                Move-BundleFile $target (Join-Path $stage "old/$name")
            }
            Move-BundleFile (Join-Path $stage "new/$name") $target
        }
        foreach ($name in $obsolete) {
            $target = Join-Path $Root $name
            if ([IO.File]::Exists($target)) {
                Move-BundleFile $target (Join-Path $stage "old/$name")
            }
        }
        if ($Launch) { & $Launch }
    } catch {
        $failure = $_
        $errors = @()
        while ($undo.Count) {
            $move = $undo.Pop()
            try { [IO.File]::Move($move[0], $move[1]) } catch { $errors += $_ }
        }
        if ($errors.Count) {
            $script:rollbackFailed = $true
            throw "Update failed ($failure). Recover the previous files from $stage. $errors"
        }
        if (Test-Path -LiteralPath $stage) { Remove-Item -LiteralPath $stage -Recurse -Force }
        throw $failure
    }
    Remove-Item -LiteralPath $stage -Recurse -Force
}
