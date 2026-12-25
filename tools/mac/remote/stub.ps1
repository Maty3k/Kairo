# SPDX-License-Identifier: GPL-3.0-or-later
# Loader for tools/mac/pc. The Mac sends this file as -EncodedCommand (Base64 of UTF-16LE), so
# no quoting survives or breaks between bash, ssh, the PC's SSH shell (cmd.exe /d /c) and pwsh. It
# reads the real script from stdin as UTF-8 and runs it. Every script ends by printing
# "@@KAIRO-EXIT <code>". Comment lines are dropped before encoding: cmd.exe allows 8191 characters.
#
# tools/mac/pc puts reset.ps1 in front of it, which makes the environment the machine's.
$utf8 = [Text.UTF8Encoding]::new($false)
try { [Console]::OutputEncoding = $utf8 } catch { }
$reader = [IO.StreamReader]::new([Console]::OpenStandardInput(), $utf8)
$source = $reader.ReadToEnd()
$reader.Dispose()
try {
    & ([scriptblock]::Create($source))
    [Console]::Out.WriteLine('@@KAIRO-EXIT 0')
} catch {
    [Console]::Out.WriteLine('error: ' + $_.Exception.Message)
    if ($_.InvocationInfo -and $_.InvocationInfo.Line) {
        [Console]::Out.WriteLine('  at: ' + $_.InvocationInfo.Line.Trim())
    }
    [Console]::Out.WriteLine('@@KAIRO-EXIT 1')
}
