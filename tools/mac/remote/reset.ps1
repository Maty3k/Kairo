# SPDX-License-Identifier: GPL-3.0-or-later
# The environment of Claude's elevated sessions on the PC. tools/mac/pc puts this in front of both
# scripts it starts there: stub.ps1 (every verb) and git-service.ps1 (git's transport for pc sync).
#
# The sessions are elevated, but Win32-OpenSSH gives them your user variables, which any program
# running as you can change. So every variable this session has, wherever it came from, goes back to
# its machine value, or away if the machine sets none. Only the names of your own folders and
# account stay; the scripts treat those as yours. PATH is the machine's alone, modules load only
# from admin-only folders, and Git reads the admin-only C:\kairo\tools\gitconfig instead of your
# .gitconfig (tools/pc/bootstrap.ps1 writes it).
#
# This can't reach what pwsh does while it starts, before any script runs: tools/mac/pc's
# CLEAN_START settles the variables .NET reads then, and docs/milestones/M1.md lists what is left.
#
# No command runs before PSModulePath names admin-only folders: PowerShell 7 lists your
# Documents\PowerShell\Modules first and loads a module from there on a command's first use. Until
# then only .NET runs (CI checks this), and the system folders come from Windows, not from
# variables. They come first, because the machine's own values are written with them (%SystemRoot%).
$ErrorActionPreference = 'Stop'
# First: Windows works out ProgramData from it.
$env:SystemDrive = [IO.Path]::GetPathRoot([Environment]::GetFolderPath('Windows')).TrimEnd('\')
$folders = @{
    SystemRoot = 'Windows'; ProgramData = 'CommonApplicationData'; ALLUSERSPROFILE = 'CommonApplicationData'
    ProgramFiles = 'ProgramFiles'; ProgramW6432 = 'ProgramFiles'; 'ProgramFiles(x86)' = 'ProgramFilesX86'
    CommonProgramFiles = 'CommonProgramFiles'; CommonProgramW6432 = 'CommonProgramFiles'; 'CommonProgramFiles(x86)' = 'CommonProgramFilesX86'
}
foreach ($name in $folders.Keys) { [Environment]::SetEnvironmentVariable($name, [Environment]::GetFolderPath($folders[$name])) }
$env:COMPUTERNAME = [Environment]::MachineName
$keep = @($folders.Keys) + @('SystemDrive', 'COMPUTERNAME', 'SSH_CLIENT', 'SSH_CONNECTION', 'TEMP', 'TMP', 'USERPROFILE', 'APPDATA', 'LOCALAPPDATA', 'HOMEDRIVE', 'HOMEPATH', 'USERNAME', 'USERDOMAIN')
# pwsh has just set this one from its own command line (-ExecutionPolicy).
$keep += 'PSExecutionPolicyPreference'
foreach ($name in @([Environment]::GetEnvironmentVariables().Keys)) {
    if ($keep -contains $name) { continue }
    $value = [Environment]::GetEnvironmentVariable($name, 'Machine')
    # PowerShell hands .NET an empty string for $null, and PowerShell 7 keeps an empty variable.
    if ($null -eq $value) { $value = [NullString]::Value }
    [Environment]::SetEnvironmentVariable($name, $value)
}
$env:PSModulePath = [string]::Join(';', @([IO.Path]::Combine($env:ProgramFiles, 'PowerShell', 'Modules'), [IO.Path]::Combine($PSHOME, 'Modules'), [IO.Path]::Combine([Environment]::SystemDirectory, 'WindowsPowerShell', 'v1.0', 'Modules')))
$env:Path = [Environment]::GetEnvironmentVariable('Path', 'Machine')
$env:GIT_CONFIG_GLOBAL = 'C:\kairo\tools\gitconfig'
# Git's other per-user files (~/.config/git/attributes and ignore) come from an admin-only folder.
$env:HOME = 'C:\kairo\tools\home'
$env:XDG_CONFIG_HOME = 'C:\kairo\tools\home'
