# SPDX-License-Identifier: GPL-3.0-or-later
# Git transport for "pc sync": tools/mac/pc acts as git's ssh program (GIT_SSH_VARIANT=simple)
# and sends this file as -EncodedCommand after replacing GIT_SERVICE and GIT_REPO with checked
# values (receive-pack or upload-pack; C:/kairo/src). It replaces git's own remote command
# "git-receive-pack 'C:/kairo/src'", which the PC's shell would have to parse: Git for Windows
# keeps git-receive-pack off PATH, and quoting through Win32-OpenSSH is fragile. git inherits
# this process's stdin and stdout, so the pack data passes untouched. Its stderr goes to a log
# file in the admin-only C:\kairo\jobs instead, so that nothing can mix text into the pack stream
# and nothing elevated writes where your account could plant a link.
#
# This runs elevated. tools/mac/pc puts reset.ps1 in front of it, as it does for stub.ps1: the
# environment is the machine's, and Git reads the admin-only settings in C:\kairo\tools\gitconfig
# instead of your .gitconfig (which could make elevated git run a command).
# Comment lines are dropped before encoding: cmd.exe allows 8191 characters.
# Git for Windows' machine install (as in lib.ps1), and nothing else: the machine PATH can hold
# folders your account writes.
$git = [IO.Path]::Combine($env:ProgramFiles, 'Git', 'cmd', 'git.exe')
if (-not [IO.File]::Exists($git)) {
    [Console]::Error.WriteLine('pc: Git for Windows is missing from Program Files on the PC')
    exit 1
}
$ErrorActionPreference = 'Continue'
& $git 'GIT_SERVICE' 'GIT_REPO' 2>> 'C:\kairo\jobs\git-transport.log'
exit $LASTEXITCODE
