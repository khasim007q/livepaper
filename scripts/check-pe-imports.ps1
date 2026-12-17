<#
.SYNOPSIS
    Audits a Windows PE/PE32+ binary's imported DLLs for universal Windows portability.

.DESCRIPTION
    Parses the PE Import Directory (and Delay-Load Import Directory) directly from
    the binary bytes with zero external dependencies (no dumpbin required).
    Fails with exit code 1 if any non-inbox MSVC/UCRT runtime DLL is imported,
    ensuring static CRT (+crt-static) release builds run on arbitrary Windows 10/11 PCs.

.EXAMPLE
    .\scripts\check-pe-imports.ps1 -Path target\release\livepaper.exe
#>
[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)]
    [string]$Path
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$ForbiddenPatterns = @(
    'vcruntime*',
    'msvcp*',
    'concrt*',
    'mfc*',
    'vccorlib*',
    'ucrtbase*',
    'api-ms-win-crt-*'
)

function Read-UInt16LE([byte[]]$Buf, [int]$Offset) {
    if ($Offset -lt 0 -or ($Offset + 2) -gt $Buf.Length) {
        throw "Unexpected EOF reading UInt16 at offset $Offset."
    }
    return [System.BitConverter]::ToUInt16($Buf, $Offset)
}

function Read-UInt32LE([byte[]]$Buf, [int]$Offset) {
    if ($Offset -lt 0 -or ($Offset + 4) -gt $Buf.Length) {
        throw "Unexpected EOF reading UInt32 at offset $Offset."
    }
    return [System.BitConverter]::ToUInt32($Buf, $Offset)
}

function Read-UInt64LE([byte[]]$Buf, [int]$Offset) {
    if ($Offset -lt 0 -or ($Offset + 8) -gt $Buf.Length) {
        throw "Unexpected EOF reading UInt64 at offset $Offset."
    }
    return [System.BitConverter]::ToUInt64($Buf, $Offset)
}

function Read-AsciiZ([byte[]]$Buf, [int]$Offset) {
    if ($Offset -lt 0 -or $Offset -ge $Buf.Length) {
        return $null
    }
    $end = $Offset
    $limit = [Math]::Min($Buf.Length, $Offset + 512)
    while ($end -lt $limit -and $Buf[$end] -ne 0) {
        $end++
    }
    if ($end -eq $Offset) {
        return ''
    }
    return [System.Text.Encoding]::ASCII.GetString($Buf, $Offset, $end - $Offset)
}

function Resolve-RvaToOffset([uint32]$Rva, [object[]]$Sections, [int]$FileLength) {
    if ($Rva -eq 0) {
        return -1
    }
    foreach ($sec in $Sections) {
        $span = [Math]::Max([uint64]$sec.VirtualSize, [uint64]$sec.SizeOfRawData)
        $start = [uint64]$sec.VirtualAddress
        if ([uint64]$Rva -ge $start -and [uint64]$Rva -lt ($start + $span)) {
            $delta = [uint64]$Rva - $start
            if ($sec.PointerToRawData -eq 0 -or $delta -ge [uint64]$sec.SizeOfRawData) {
                return -1
            }
            $fileOff = [uint64]$sec.PointerToRawData + $delta
            if ($fileOff -ge [uint64]$FileLength) {
                return -1
            }
            return [int]$fileOff
        }
    }
    return -1
}

if (-not (Test-Path -LiteralPath $Path -PathType Leaf)) {
    [Console]::Error.WriteLine("ERROR: File not found: $Path")
    exit 1
}

$resolvedPath = (Resolve-Path -LiteralPath $Path).Path
$bytes = [System.IO.File]::ReadAllBytes($resolvedPath)

if ($bytes.Length -lt 64 -or $bytes[0] -ne 0x4D -or $bytes[1] -ne 0x5A) {
    [Console]::Error.WriteLine("ERROR: Not a valid DOS/PE executable (missing MZ header): $resolvedPath")
    exit 1
}

$peOffset = [int](Read-UInt32LE $bytes 0x3C)
if ($peOffset -lt 0 -or ($peOffset + 24) -gt $bytes.Length) {
    [Console]::Error.WriteLine("ERROR: Invalid PE header offset ($peOffset) in: $resolvedPath")
    exit 1
}

if ($bytes[$peOffset] -ne 0x50 -or $bytes[$peOffset + 1] -ne 0x45 -or $bytes[$peOffset + 2] -ne 0x00 -or $bytes[$peOffset + 3] -ne 0x00) {
    [Console]::Error.WriteLine("ERROR: Missing PE signature at offset $peOffset in: $resolvedPath")
    exit 1
}

$coffOffset = $peOffset + 4
$numSections = [int](Read-UInt16LE $bytes ($coffOffset + 2))
$sizeOfOptionalHeader = [int](Read-UInt16LE $bytes ($coffOffset + 16))

$optOffset = $coffOffset + 20
if (($optOffset + $sizeOfOptionalHeader) -gt $bytes.Length -or $sizeOfOptionalHeader -lt 2) {
    [Console]::Error.WriteLine("ERROR: Invalid PE Optional Header size in: $resolvedPath")
    exit 1
}

$magic = Read-UInt16LE $bytes $optOffset
if ($magic -eq 0x010B) {
    $peFormat = 'PE32'
    $imageBase = [uint64](Read-UInt32LE $bytes ($optOffset + 28))
    $numRvaOffset = $optOffset + 92
    $dataDirOffset = $optOffset + 96
} elseif ($magic -eq 0x020B) {
    $peFormat = 'PE32+'
    $imageBase = Read-UInt64LE $bytes ($optOffset + 24)
    $numRvaOffset = $optOffset + 108
    $dataDirOffset = $optOffset + 112
} else {
    [Console]::Error.WriteLine(("ERROR: Unsupported PE Optional Header magic: 0x{0:X4}" -f $magic))
    exit 1
}

$numDataDirs = [int](Read-UInt32LE $bytes $numRvaOffset)

$sectionTableOffset = $optOffset + $sizeOfOptionalHeader
$sections = @()
for ($i = 0; $i -lt $numSections; $i++) {
    $secOff = $sectionTableOffset + ($i * 40)
    if (($secOff + 40) -gt $bytes.Length) {
        [Console]::Error.WriteLine("ERROR: Truncated PE section table in: $resolvedPath")
        exit 1
    }
    $sections += [PSCustomObject]@{
        VirtualSize      = Read-UInt32LE $bytes ($secOff + 8)
        VirtualAddress   = Read-UInt32LE $bytes ($secOff + 12)
        SizeOfRawData    = Read-UInt32LE $bytes ($secOff + 16)
        PointerToRawData = Read-UInt32LE $bytes ($secOff + 20)
    }
}

$imports = New-Object System.Collections.Generic.List[object]
$seen = New-Object System.Collections.Generic.HashSet[string] ([System.StringComparer]::OrdinalIgnoreCase)

# 1. Standard Import Directory (DataDirectory[1])
$importDirRva = [uint32]0
$importDirSize = [uint32]0
if ($numDataDirs -gt 1) {
    $importDirRva = Read-UInt32LE $bytes ($dataDirOffset + (1 * 8))
    $importDirSize = Read-UInt32LE $bytes ($dataDirOffset + (1 * 8) + 4)
}

if ($importDirRva -ne 0) {
    $descOffset = Resolve-RvaToOffset $importDirRva $sections $bytes.Length
    if ($descOffset -lt 0) {
        [Console]::Error.WriteLine(("ERROR: Could not map Import Directory RVA 0x{0:X8} to file offset." -f $importDirRva))
        exit 1
    }

    while (($descOffset + 20) -le $bytes.Length) {
        $origFirstThunk = Read-UInt32LE $bytes ($descOffset + 0)
        $timeDateStamp  = Read-UInt32LE $bytes ($descOffset + 4)
        $forwarderChain = Read-UInt32LE $bytes ($descOffset + 8)
        $nameRva        = Read-UInt32LE $bytes ($descOffset + 12)
        $firstThunk     = Read-UInt32LE $bytes ($descOffset + 16)

        if ($origFirstThunk -eq 0 -and $timeDateStamp -eq 0 -and $forwarderChain -eq 0 -and $nameRva -eq 0 -and $firstThunk -eq 0) {
            break
        }

        if ($nameRva -ne 0) {
            $nameOffset = Resolve-RvaToOffset $nameRva $sections $bytes.Length
            if ($nameOffset -lt 0) {
                [Console]::Error.WriteLine(("ERROR: Could not map imported DLL name RVA 0x{0:X8}." -f $nameRva))
                exit 1
            }
            $dllName = Read-AsciiZ $bytes $nameOffset
            if (-not [string]::IsNullOrWhiteSpace($dllName)) {
                $key = "std:$dllName"
                if ($seen.Add($key)) {
                    $imports.Add([PSCustomObject]@{ Name = $dllName; Kind = 'import' })
                }
            }
        }

        $descOffset += 20
    }
}

# 2. Delay-Load Import Directory (DataDirectory[13])
$delayDirRva = [uint32]0
if ($numDataDirs -gt 13) {
    $delayDirRva = Read-UInt32LE $bytes ($dataDirOffset + (13 * 8))
}

if ($delayDirRva -ne 0) {
    $delayOffset = Resolve-RvaToOffset $delayDirRva $sections $bytes.Length
    if ($delayOffset -lt 0) {
        [Console]::Error.WriteLine(("ERROR: Could not map Delay-Load Import Directory RVA 0x{0:X8} to file offset." -f $delayDirRva))
        exit 1
    }

    while (($delayOffset + 32) -le $bytes.Length) {
        $grAttrs    = Read-UInt32LE $bytes ($delayOffset + 0)
        $dllNameVal = Read-UInt32LE $bytes ($delayOffset + 4)
        $hmodVal    = Read-UInt32LE $bytes ($delayOffset + 8)
        $iatVal     = Read-UInt32LE $bytes ($delayOffset + 12)

        if ($dllNameVal -eq 0 -and $hmodVal -eq 0 -and $iatVal -eq 0) {
            break
        }

        if ($dllNameVal -ne 0) {
            if (($grAttrs -band 1) -ne 0) {
                $nameRva = $dllNameVal
            } else {
                if ([uint64]$dllNameVal -lt $imageBase) {
                    [Console]::Error.WriteLine(("ERROR: Invalid VA-based delay-load DLL name 0x{0:X8}." -f $dllNameVal))
                    exit 1
                }
                $nameRva = [uint32]([uint64]$dllNameVal - $imageBase)
            }
            $nameOffset = Resolve-RvaToOffset $nameRva $sections $bytes.Length
            if ($nameOffset -lt 0) {
                [Console]::Error.WriteLine(("ERROR: Could not map delay-load DLL name RVA 0x{0:X8}." -f $nameRva))
                exit 1
            }
            $dllName = Read-AsciiZ $bytes $nameOffset
            if (-not [string]::IsNullOrWhiteSpace($dllName)) {
                $key = "delay:$dllName"
                if ($seen.Add($key)) {
                    $imports.Add([PSCustomObject]@{ Name = $dllName; Kind = 'delay-load' })
                }
            }
        }

        $delayOffset += 32
    }
}

if ($importDirRva -ne 0 -and $imports.Count -eq 0) {
    [Console]::Error.WriteLine("ERROR: Import directory was present (size $importDirSize) but 0 DLLs were parsed.")
    exit 1
}

$sortedImports = @($imports | Sort-Object -Property Name, Kind)
$forbiddenHits = New-Object System.Collections.Generic.List[object]

Write-Host "PE Import Audit: $resolvedPath ($peFormat, $($sortedImports.Count) imported DLLs)"
foreach ($imp in $sortedImports) {
    $matchedPattern = $null
    foreach ($pattern in $ForbiddenPatterns) {
        if ($imp.Name -like $pattern) {
            $matchedPattern = $pattern
            break
        }
    }

    $tag = if ($imp.Kind -eq 'delay-load') { ' [delay-load]' } else { '' }
    if ($null -ne $matchedPattern) {
        $forbiddenHits.Add([PSCustomObject]@{ Name = $imp.Name; Kind = $imp.Kind; Pattern = $matchedPattern })
        Write-Host ("  [FORBIDDEN] {0}{1} (matches '{2}')" -f $imp.Name, $tag, $matchedPattern)
    } else {
        Write-Host ("  [OK]        {0}{1}" -f $imp.Name, $tag)
    }
}

if ($forbiddenHits.Count -gt 0) {
    $names = ($forbiddenHits | ForEach-Object { $_.Name }) -join ', '
    [Console]::Error.WriteLine("FAIL: Found $($forbiddenHits.Count) forbidden non-inbox runtime DLL import(s): $names")
    [Console]::Error.WriteLine("Ensure MSVC static CRT (-C target-feature=+crt-static) is active for this build.")
    exit 1
}

Write-Host "PASS: Zero non-inbox MSVC/UCRT runtime DLL imports detected."
exit 0
