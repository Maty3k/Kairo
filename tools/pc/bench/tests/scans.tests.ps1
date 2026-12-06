# SPDX-License-Identifier: GPL-3.0-or-later
#
# tools/pc/bench/tests/scans.tests.ps1 - research 17 section 6's scans of the PowerShell scripts.
# Project: https://github.com/Maty3k/Kairo
# Design: docs/research/17-loadgen-bench/README.md sections 2 (item 1), 5 and 6.
#
#   pwsh -NoProfile -File tools/pc/bench/tests/scans.tests.ps1
#
# CI's house-rules scan reads only the Rust files under crates/ (M1, How M1 jobs run on the PC:
# Privacy), so these scans keep the Never list in tools/**/*.ps1. They walk the syntax tree that
# System.Management.Automation.Language.Parser builds, never the text: a regular expression would
# trip on [IO.Path]:: and miss a member written in quotes. Each rule runs over the real files, and
# over synthetic snippets, some that it must flag and some that it must pass, so a broken scan fails
# a case. It prints one line per case and exits 0 when every case passed, 1 when one failed.
#
# The scripts each rule covers:
# - the bench scripts: tools/pc/bench/*.ps1, the libraries the elevated session dot-sources;
# - the elevated scripts: the bench scripts and tools/mac/remote/*.ps1, the verb bodies the elevated
#   SSH session runs;
# - the elevated bench scripts: the bench scripts and the bench verbs, tools/mac/remote/bench*.ps1;
# - the registry readers: tools/pc/bench/regdiff.ps1 and tools/mac/remote/amd-diff.ps1, the AMD
#   settings diff;
# - every script: tools/**/*.ps1, the tests included.
#
# A command's module qualifier is dropped before its name is matched, in every rule:
# Microsoft.PowerShell.Management\Get-Process is Get-Process.
#
# R1 Module lists (CLAUDE.md, Never 3), in the bench scripts: no member named Path, MainModule,
#    Modules, Company, FileVersion, ProductVersion, Description, Product or CommandLine on anything
#    but a type literal ([IO.Path]::Combine is fine), whether written $p.Path, $p.'Path',
#    $p.get_Path(), $p.PSObject.Properties['Path'] or as a cmdlet's property argument (Select-Object
#    Path, ForEach-Object Path), a wildcard that matches one included (Select-Object *, P*); and no
#    member name computed at run time. Where-Object (?, where) and ForEach-Object (%, foreach) read
#    only the property or member they name, their first positional argument or -Property's or
#    -MemberName's value: not the value Where-Object compares (Where-Object Name -like '*Version*'),
#    nor the arguments ForEach-Object passes (ForEach-Object Trim '*'). On a process the first eight
#    go through MainModule, which opens it with memory-read rights and lists its modules, and
#    CommandLine is a WMI query for its command line (research 17 section 5.3). Nor anything that
#    gives a Process object, whose every property a whole-object read (Format-List *,
#    ConvertTo-Json) would read: Get-Process (gps, ps), GetProcessById or GetProcessesByName.
#    Get-ProcessIdAndName, R2's one helper, gives names.
# R2 Process lists, in every script: GetProcesses only in the one helper, a function that loops
#    over it reading only Id and ProcessName (and Dispose) of each process and returns
#    [pscustomobject]@{ Id; Name }; Get-Process only by name or id (status.ps1's LogonUI lookup
#    stays allowed), never matching every name, and never with -Module or -FileVersionInfo, which
#    list modules; Get-CimInstance or Get-WmiObject over Win32_Process only with a WHERE clause,
#    since without one it lists every program's path and command line.
# R3 Add-Type and Import-Csv, in the elevated scripts: Add-Type compiles in a folder the owner's
#    programs can write (M1, Carried over from M0), and Import-Csv opens a path by its name, which a
#    link in logs\ could redirect (research 17 section 2 item 16). Add-Type -AssemblyName compiles
#    nothing, so it passes when every name is written out and on R3's list: assemblies pwsh ships,
#    which it loads from its own folder (System.IO.Compression.ZipFile unpacks the FFmpeg zip).
#    pwsh 7 loads a path as it is, and looks for any other name in the current folder, which no
#    elevated script sets; so another name, a path, a name computed at run time, a splat, a
#    positional argument and every other parameter (-TypeDefinition, -MemberDefinition, -Path,
#    -LiteralPath, -OutputAssembly) are flagged. The bootstrap, which the owner runs, keeps its
#    Add-Type. Synthetic input (CLAUDE.md, Never 4: SendInput, SendKeys, SendWait, keybd_event,
#    mouse_event) in every script, as a command or member name, and in strings outside the tests,
#    where an Add-Type definition would carry it.
# R4 File writes, in the elevated bench scripts: none, except Write-TextFileAtomic's decision file
#    (research 17 sections 4.2 and 4.6), and only when its path (-Path, else the first positional
#    argument) names that file: a string ending in .decision.json, or a variable named
#    $decisionFile or $decisionPath. Cmdlets that write files, items or properties; Start-Process
#    (start, saps) with -RedirectStandardOutput or -RedirectStandardError (RSO, RSE) or splatted
#    arguments; a > or >> redirection other than to $null; [IO.File] and [IO.Directory] beyond their
#    reading members; FileStream, StreamWriter or BinaryWriter in any form, a conversion
#    ([IO.StreamWriter]$f creates the file), -as or a typed variable included; members that write,
#    move or delete, Create among them; and Open, unless it is Open(Open, Read) written out
#    (FileInfo.Open(mode) alone opens for reading and writing). A member called by name counts as
#    a call: the one ForEach-Object (%, foreach) calls, its first positional argument or
#    -MemberName's value, a wildcard that matches one included (ForEach-Object Delete, Del*, Open
#    Create), and .ForEach's first argument (.ForEach('Delete')). A type may be written with or
#    without its namespace (using namespace System.IO).
# R5 Dot-sourcing safely (research 17 section 2 item 1), in the bench scripts: function definitions
#    and, last, one command line guarded by $MyInvocation.InvocationName -ne '.'; no script param
#    block (dot-sourcing would bind it), no begin or process block, no exit outside the guard, no
#    Mandatory parameter and no Read-Host (-NonInteractive can't prompt).
# R6 Windows PowerShell 5.1's grammar, in every script: no ?:, &&, ||, ??, ??=, ?., ?[, background
#    &, `u{} escape or number suffix (y, uy, s, us, u, ul, n, also before a multiplier: 1ukb), which
#    PowerShell 7 added. CI parses every script with 5.1 on Windows; this rule catches them on the
#    Mac and on Linux too.
#
# R7 Registry writes, in the registry readers (research 17 section 5.5: AMD's settings are never
#    written). R7 is a guard against slips in these two files, not a proof that they can't write:
#    it flags the forms below and nothing else. It reads only these two files, not lib.ps1 or the
#    prelude, which run in the same session, and it can't tell what a program does once it runs.
#    - As a command: a cmdlet that writes items or properties (Set-ItemProperty, New-Item,
#      New-ItemProperty, Remove-Item, their kin and their aliases, such as si, clp, rni and cpi),
#      and Invoke-CimMethod or Invoke-WmiMethod (icim, iwmi).
#    - A member named SetValue, CreateSubKey, DeleteValue, DeleteSubKey, DeleteSubKeyTree,
#      SetAccessControl, RegWrite or RegDelete (WScript.Shell's), on anything; and one of those
#      names called by name, written as a constant: ForEach-Object's member (%, foreach: its first
#      positional argument or -MemberName's value, a wildcard that matches one included),
#      .ForEach's first argument, and an index on anything ($key.PSObject.Methods['SetValue']).
#    - OpenSubKey, unless $false is its second and last argument: $true, a variable or a permission
#      check can open a key for writing.
#    - A member expression whose name is computed at run time ($key.$method()).
#    - reg, regedit, regedt32 or regini, with or without .exe: as a command, by name or path, and
#      as a word of any string, quoted, expandable or bare, whose leaf (after the last \, / or :)
#      is one, words ending at white space, quotes and & | ; < > ( ) , = and the backtick. So
#      "$env:SystemRoot\System32\reg.exe", Join-Path ... 'System32\reg.exe' and "echo x&reg add"
#      are all flagged.
#    - StdRegProv, WMI's registry class, in any token but a comment; and WMI's class type,
#      [wmiclass] (System.Management.ManagementClass), in any form: a type literal, a conversion,
#      -as, a typed variable or parameter, or New-Object's type name.
#    - These ways to run code or a program: a command whose name is computed at run time (& $exe,
#      & (Join-Path ...)); Invoke-Expression (iex), [scriptblock]::Create, InvokeScript,
#      NewScriptBlock and AddScript, which run code built from a string; pwsh, powershell and cmd
#      as a command, by name or path, with or without .exe; Start-Process (start, saps) with
#      splatted arguments, or whose program (-FilePath or its aliases -PSPath and -Path, else the
#      first positional argument) isn't a constant or is one of those shells;
#      System.Diagnostics.Process and ProcessStartInfo in any form, as for [wmiclass]; and
#      lib.ps1's Invoke-Native, Invoke-Git and Start-KairoJob, which run a program, git or a job
#      with what their caller gives.
#    One exception: amd-diff.ps1 loads regdiff.ps1's text from the prelude with exactly
#    . ([scriptblock]::Create($Utf8NoBom.GetString([Convert]::FromBase64String([string]$Pc['RegdiffB64']))))
#    and R7 scans that text as regdiff.ps1 itself. Only the [scriptblock]::Create inside that load
#    is excused.
#
# Rules: ASCII only; Windows PowerShell 5.1 syntax (CI parses tools/** there); no Add-Type. The
# snippets below are strings, which these rules never read as code, except R3's strings check,
# which skips the tests.

. (Join-Path $PSScriptRoot 'testlib.ps1')

$script:ToolsDir = [IO.Path]::GetFullPath((Join-Path (Join-Path $BenchDir '..') '..'))
$script:RepoDir = [IO.Path]::GetFullPath((Join-Path $script:ToolsDir '..'))

# --- Sources: a file or a snippet, parsed ------------------------------------------------------

function New-ScanSource([string] $Name, $Ast, $Tokens, [bool] $IsTest) {
    return [pscustomobject]@{ Name = $Name; Ast = $Ast; Tokens = $Tokens; IsTest = $IsTest }
}

function Get-ScanName([string] $Full) {
    # A file's path from the repository's root, with forward slashes.
    $relative = $Full.Substring($script:RepoDir.TrimEnd([char]'\', [char]'/').Length).TrimStart([char]'\', [char]'/')
    return $relative.Replace('\', '/')
}

function Read-ScanFile([string] $Full) {
    $tokens = $null
    $errors = $null
    $ast = [Management.Automation.Language.Parser]::ParseFile($Full, [ref] $tokens, [ref] $errors)
    $name = Get-ScanName $Full
    if (@($errors).Count -gt 0) { throw ($name + ' does not parse: ' + $errors[0].Message) }
    return (New-ScanSource $name $ast $tokens ($name -match '/tests/'))
}

function ConvertTo-ScanSource([string] $Text, [string] $Name = 'snippet.ps1', [switch] $IsTest) {
    $tokens = $null
    $errors = $null
    $ast = [Management.Automation.Language.Parser]::ParseInput($Text, [ref] $tokens, [ref] $errors)
    if (@($errors).Count -gt 0) { throw ('a snippet does not parse (' + $errors[0].Message + '): ' + $Text) }
    return (New-ScanSource $Name $ast $tokens $IsTest.IsPresent)
}

function New-ScanFinding($Source, $Node, [string] $What) {
    return ($Source.Name + ':' + $Node.Extent.StartLineNumber + ': ' + $What)
}

function Find-ScanNodes($Ast, [type] $Type) {
    # Every node of that type in the tree, nested script blocks included.
    return @($Ast.FindAll({ param($n) $n -is $Type }.GetNewClosure(), $true))
}

function Get-ScanStrings($Node) {
    # The string constants an argument holds: itself, or the items of an array literal.
    $out = [Collections.Generic.List[string]]::new()
    if ($Node -is [Management.Automation.Language.CommandParameterAst]) {
        if ($null -eq $Node.Argument) { return ,$out.ToArray() }
        $Node = $Node.Argument
    }
    if ($Node -is [Management.Automation.Language.StringConstantExpressionAst]) {
        $out.Add($Node.Value)
    } elseif ($Node -is [Management.Automation.Language.ArrayLiteralAst]) {
        foreach ($item in $Node.Elements) {
            if ($item -is [Management.Automation.Language.StringConstantExpressionAst]) { $out.Add($item.Value) }
        }
    }
    return ,$out.ToArray()
}

function Find-ScanQuotedStrings($Ast) {
    # The strings written in quotes, here-strings included: not the bare words that name a
    # command, a member or an unquoted argument.
    return @($Ast.FindAll({ param($n) ($n -is [Management.Automation.Language.StringConstantExpressionAst] -and
                [string]$n.StringConstantType -ne 'BareWord') -or $n -is [Management.Automation.Language.ExpandableStringExpressionAst] }, $true))
}

function Get-ScanMemberName($Node) {
    # A member expression's name, or $null when it is computed at run time.
    if ($Node.Member -is [Management.Automation.Language.StringConstantExpressionAst]) { return $Node.Member.Value }
    return $null
}

function Test-ScanInside($Inner, $Outer) {
    return ($Outer.Extent.StartOffset -le $Inner.Extent.StartOffset -and $Inner.Extent.EndOffset -le $Outer.Extent.EndOffset)
}

function Get-ScanFunction($Node) {
    # The function definition that holds the node, or $null at a script's top level.
    $parent = $Node.Parent
    while ($null -ne $parent -and $parent -isnot [Management.Automation.Language.FunctionDefinitionAst]) { $parent = $parent.Parent }
    return $parent
}

function Get-ScanCommandName($Command) {
    # A command's name without its module qualifier, the text after the last '\'
    # (Microsoft.PowerShell.Management\Get-Process runs Get-Process), or $null when the name is
    # computed at run time.
    $name = $Command.GetCommandName()
    if ($null -eq $name) { return $null }
    return $name.Substring($name.LastIndexOf([char]'\') + 1)
}

function Test-ScanIoType([string] $TypeName, [string[]] $Names) {
    # Whether a type name is one of these System.IO types, or an array of one, written with its
    # namespace, with IO. alone, or bare after 'using namespace System.IO'.
    return ($TypeName -match ('^((System\.)?IO\.)?(' + ($Names -join '|') + ')(\[\])?\z'))
}

function Get-ScanWildcardHits([string] $Name, [string[]] $Members) {
    # The members a wildcard (*, P*, Pa?h, [P]ath) matches, ignoring case; one that doesn't parse
    # matches them all. $null when the name holds no wildcard.
    if ($Name.IndexOfAny([char[]]@('*', '?', '[')) -lt 0) { return $null }
    $pattern = [Management.Automation.WildcardPattern]::new($Name, [Management.Automation.WildcardOptions]::IgnoreCase)
    $hits = [Collections.Generic.List[string]]::new()
    foreach ($member in $Members) {
        $isMatch = $true
        try { $isMatch = $pattern.IsMatch($member) } catch { $isMatch = $true }
        if ($isMatch) { $hits.Add($member) }
    }
    return ,$hits.ToArray()
}

# Where-Object's and ForEach-Object's parameters that take a value, with the common ones and their
# aliases. Any other is a switch (-like, -eq, -Not, -AsJob, -WhatIf, -Verbose), and a switch's
# whole name wins over a valued name it begins: Where-Object's -In is a switch, not -InputObject.
$script:CommonValued = @('ErrorAction', 'EA', 'WarningAction', 'WA', 'InformationAction', 'InfA', 'ProgressAction', 'proga',
    'ErrorVariable', 'EV', 'WarningVariable', 'WV', 'InformationVariable', 'IV', 'OutVariable', 'OV', 'OutBuffer', 'OB',
    'PipelineVariable', 'PV')
$script:WhereCommands = @('Where-Object', '?', 'where')
$script:WhereValued = @('Property', 'Value', 'InputObject', 'FilterScript') + $script:CommonValued
$script:ForEachCommands = @('ForEach-Object', '%', 'foreach')
$script:ForEachValued = @('MemberName', 'ArgumentList', 'Args', 'InputObject', 'Process', 'Begin', 'End', 'RemainingScripts',
    'Parallel', 'ThrottleLimit', 'TimeoutSeconds') + $script:CommonValued

function Test-ScanValuedParameter([string] $Given, [string[]] $Valued, [string[]] $Switches) {
    # Whether a parameter as written takes the next element as its value: a valued parameter's name
    # or alias, or the start of one (PowerShell takes a prefix), unless it is a switch's whole name.
    if ($Switches -contains $Given) { return $false }
    foreach ($name in $Valued) {
        if ($name.StartsWith($Given, [StringComparison]::OrdinalIgnoreCase)) { return $true }
    }
    return $false
}

function Test-ScanNamedParameter([string] $Given, [string[]] $Names) {
    # Whether a parameter as written names one of these (a parameter and its aliases): a name or the
    # start of one, since PowerShell takes a prefix of an alias too (Start-Process -Pat is -Path).
    foreach ($name in $Names) {
        if ($name.StartsWith($Given, [StringComparison]::OrdinalIgnoreCase)) { return $true }
    }
    return $false
}

function Get-ScanCall($Command, [string[]] $NameParameter, [string[]] $Valued, [string[]] $Switches) {
    # What a command names, as PowerShell binds it: Where-Object's property, ForEach-Object's member,
    # Start-Process's program; and what ForEach-Object passes. .Name: $NameParameter's value when it
    # is written (the parameter or one of its aliases, given whole or as a prefix), else the first
    # positional argument, or $null. .Arguments: -ArgumentList's items when it is written, else the
    # positional arguments after the name. A splat binds by name, so it is neither.
    $name = $null
    $named = $false
    $listed = $null
    $positional = [Collections.Generic.List[object]]::new()
    $elements = $Command.CommandElements
    for ($i = 1; $i -lt $elements.Count; $i++) {
        $element = $elements[$i]
        if ($element -is [Management.Automation.Language.VariableExpressionAst] -and $element.Splatted) { continue }
        if ($element -isnot [Management.Automation.Language.CommandParameterAst]) {
            $positional.Add($element)
            continue
        }
        $given = $element.ParameterName
        $value = $element.Argument
        if ($null -eq $value -and $i + 1 -lt $elements.Count -and (Test-ScanValuedParameter $given $Valued $Switches)) {
            $i++
            $value = $elements[$i]
        }
        if (Test-ScanNamedParameter $given $NameParameter) {
            $name = $value
            $named = $true
        } elseif ('ArgumentList'.StartsWith($given, [StringComparison]::OrdinalIgnoreCase) -or $given -eq 'Args') {
            $listed = $value
        }
    }
    $first = 0
    if (-not $named) {
        if ($positional.Count -gt 0) { $name = $positional[0] }
        $first = 1
    }
    $arguments = [Collections.Generic.List[object]]::new()
    if ($listed -is [Management.Automation.Language.ArrayLiteralAst]) {
        foreach ($item in $listed.Elements) { $arguments.Add($item) }
    } elseif ($null -ne $listed) {
        $arguments.Add($listed)
    } else {
        for ($j = $first; $j -lt $positional.Count; $j++) { $arguments.Add($positional[$j]) }
    }
    return [pscustomobject]@{ Name = $name; Arguments = $arguments.ToArray() }
}

# --- R1 module lists ---------------------------------------------------------------------------

$script:ModuleMembers = @('Path', 'MainModule', 'Modules', 'Company', 'FileVersion', 'ProductVersion', 'Description', 'Product', 'CommandLine')
# Cmdlets (and aliases) that read the properties their arguments name.
$script:PropertyCommands = @('ForEach-Object', '%', 'foreach', 'Select-Object', 'select', 'Sort-Object', 'sort',
    'Group-Object', 'group', 'Where-Object', '?', 'where', 'Measure-Object', 'measure', 'Format-Table', 'ft',
    'Format-List', 'fl', 'Format-Wide', 'fw', 'Format-Custom', 'fc', 'Compare-Object', 'compare', 'diff',
    'Export-Csv', 'epcsv', 'ConvertTo-Csv', 'ConvertTo-Html', 'Out-GridView', 'ogv')
# What gives a Process object, other than R2's one helper, which reads only Id and ProcessName.
$script:ProcessCommands = @('Get-Process', 'gps', 'ps')
$script:ProcessGetters = @('GetProcessById', 'GetProcessesByName')

function Get-ScanPropertyProblem([string] $Name) {
    # $null unless a property argument reads a banned member: by its name, or as a wildcard that
    # matches one (*, P*, Pa?h, [P]ath). A wildcard that doesn't parse counts as matching.
    if ($script:ModuleMembers -contains $Name) { return $Name }
    $hits = Get-ScanWildcardHits $Name $script:ModuleMembers
    if ($null -eq $hits -or $hits.Count -eq 0) { return $null }
    return ($Name + ', which matches ' + ($hits -join ', '))
}

function Find-ScanModuleMembers($Source) {
    $found = [Collections.Generic.List[string]]::new()
    foreach ($node in (Find-ScanNodes $Source.Ast ([Management.Automation.Language.MemberExpressionAst]))) {
        $name = Get-ScanMemberName $node
        if ($null -ne $name -and $script:ProcessGetters -contains $name) {
            # [Diagnostics.Process]::GetProcessById: on a type literal too.
            $found.Add((New-ScanFinding $Source $node ('.' + $name + ', which gives Process objects: Get-ProcessIdAndName gives names')))
            continue
        }
        if ($node.Expression -is [Management.Automation.Language.TypeExpressionAst]) { continue }
        if ($null -eq $name) {
            $found.Add((New-ScanFinding $Source $node ('a member name computed at run time: ' + $node.Extent.Text)))
        } elseif ($script:ModuleMembers -contains $name) {
            $found.Add((New-ScanFinding $Source $node ('.' + $name)))
        } elseif ($name -match '^get_(.+)\z' -and $script:ModuleMembers -contains $Matches[1]) {
            # A property's getter, $p.get_MainModule(), reads it as the property does.
            $found.Add((New-ScanFinding $Source $node ('.' + $name + '()')))
        }
    }
    foreach ($node in (Find-ScanNodes $Source.Ast ([Management.Automation.Language.IndexExpressionAst]))) {
        foreach ($name in (Get-ScanStrings $node.Index)) {
            if ($script:ModuleMembers -contains $name) { $found.Add((New-ScanFinding $Source $node ('[''' + $name + ''']'))) }
        }
    }
    foreach ($node in (Find-ScanNodes $Source.Ast ([Management.Automation.Language.CommandAst]))) {
        $command = Get-ScanCommandName $node
        if ($null -eq $command) { continue }
        if ($script:ProcessCommands -contains $command) {
            $found.Add((New-ScanFinding $Source $node ($command + ', which gives Process objects: Get-ProcessIdAndName gives names')))
            continue
        }
        if ($script:PropertyCommands -notcontains $command) { continue }
        # Where-Object and ForEach-Object read only the property or member they name, not the value
        # Where-Object compares or the arguments ForEach-Object passes; the others read every name.
        if ($script:WhereCommands -contains $command) {
            $arguments = @((Get-ScanCall $node 'Property' $script:WhereValued @('In')).Name)
        } elseif ($script:ForEachCommands -contains $command) {
            $arguments = @((Get-ScanCall $node 'MemberName' $script:ForEachValued @()).Name)
        } else {
            $arguments = @($node.CommandElements | Select-Object -Skip 1)
        }
        foreach ($argument in $arguments) {
            if ($null -eq $argument) { continue }
            foreach ($name in (Get-ScanStrings $argument)) {
                $problem = Get-ScanPropertyProblem $name
                if ($null -ne $problem) { $found.Add((New-ScanFinding $Source $node ($command + ' ' + $problem))) }
            }
        }
    }
    return ,$found.ToArray()
}

# --- R2 process lists --------------------------------------------------------------------------

function Get-ScanHelperProblem($Call) {
    # $null when this GetProcesses call is in the helper research 17 section 6 allows, else what
    # is wrong: it must be the list of a foreach whose variable is only ever read as .Id,
    # .ProcessName or .Dispose(), in a function whose every [pscustomobject] is @{ Id; Name }.
    $function = Get-ScanFunction $Call
    if ($null -eq $function) { return 'outside a function' }
    $loop = $Call.Parent
    while ($null -ne $loop -and $loop -isnot [Management.Automation.Language.ForEachStatementAst]) { $loop = $loop.Parent }
    if ($null -eq $loop -or -not (Test-ScanInside $Call $loop.Condition) -or -not (Test-ScanInside $loop $function)) {
        return 'outside a foreach over its processes'
    }
    $variable = $loop.Variable.VariablePath.UserPath
    foreach ($use in (Find-ScanNodes $loop.Body ([Management.Automation.Language.VariableExpressionAst]))) {
        if ($use.VariablePath.UserPath -ne $variable) { continue }
        $member = $use.Parent
        if ($member -isnot [Management.Automation.Language.MemberExpressionAst] -or $member.Expression -ne $use -or
            @('Id', 'ProcessName', 'Dispose') -notcontains (Get-ScanMemberName $member)) {
            return ('reading more of a process than Id and ProcessName: ' + $use.Parent.Extent.Text)
        }
    }
    $objects = 0
    foreach ($convert in (Find-ScanNodes $function ([Management.Automation.Language.ConvertExpressionAst]))) {
        if (@('pscustomobject', 'PSCustomObject', 'System.Management.Automation.PSCustomObject') -notcontains $convert.Type.TypeName.FullName) { continue }
        $keys = @()
        if ($convert.Child -is [Management.Automation.Language.HashtableAst]) {
            $keys = @($convert.Child.KeyValuePairs | ForEach-Object { $_.Item1.Extent.Text.Trim([char]39, [char]34) } | Sort-Object)
        }
        if (($keys -join ',') -ne 'Id,Name') { return ('returning more than [pscustomobject]@{ Id; Name }: ' + $convert.Extent.Text) }
        $objects++
    }
    if ($objects -eq 0) { return 'in a function that returns no [pscustomobject]@{ Id; Name }' }
    return $null
}

function Test-ScanWildcardOnly($Name) {
    return ($Name -match '^[*?]+\z')
}

function Get-ScanGetProcessProblem($Command) {
    # $null for a lookup by name or id, else what is wrong.
    $valued = @('Name', 'ProcessName', 'Id', 'PID', 'InputObject')
    $common = @('ErrorAction', 'EA', 'ErrorVariable', 'EV', 'WarningAction', 'WA', 'WarningVariable', 'WV',
        'InformationAction', 'InfA', 'InformationVariable', 'IV', 'OutVariable', 'OV', 'OutBuffer', 'OB',
        'PipelineVariable', 'PV', 'ProgressAction', 'proga')
    $filtered = $false
    $elements = $Command.CommandElements
    for ($i = 1; $i -lt $elements.Count; $i++) {
        $element = $elements[$i]
        if ($element -is [Management.Automation.Language.CommandParameterAst]) {
            $parameter = $element.ParameterName
            if (@('Module', 'FileVersionInfo', 'FV', 'FVI') -contains $parameter) { return ('-' + $parameter + ', which lists modules') }
            if ($valued -contains $parameter -or $common -contains $parameter) {
                $value = $element.Argument
                if ($null -eq $value -and $i + 1 -lt $elements.Count) {
                    $i++
                    $value = $elements[$i]
                }
                if ($valued -contains $parameter) {
                    foreach ($name in (Get-ScanStrings $value)) {
                        if (Test-ScanWildcardOnly $name) { return ('-' + $parameter + ' ' + $name + ', which matches every process') }
                    }
                    $filtered = $true
                }
                continue
            }
            if (@('Verbose', 'VB', 'Debug', 'DB') -contains $parameter) { continue }
            return ('-' + $parameter + ': write -Name or -Id')
        }
        if ($element -is [Management.Automation.Language.VariableExpressionAst] -and $element.Splatted) { return 'splatted arguments: write -Name or -Id' }
        # A positional argument binds to -Name.
        foreach ($name in (Get-ScanStrings $element)) {
            if (Test-ScanWildcardOnly $name) { return ($name + ', which matches every process') }
        }
        $filtered = $true
    }
    if (-not $filtered) { return 'no -Name or -Id: it lists every process' }
    return $null
}

function Get-ScanProcessQueryProblem($Command) {
    # $null unless the command queries Win32_Process with neither -Filter nor a WHERE clause.
    $strings = @($Command.FindAll({ param($n) $n -is [Management.Automation.Language.StringConstantExpressionAst] -or $n -is [Management.Automation.Language.ExpandableStringExpressionAst] }, $true))
    $mentions = @($strings | Where-Object { $_.Value -match '(?i)\bWin32_Process\b' })
    if ($mentions.Count -eq 0) { return $null }
    foreach ($element in $Command.CommandElements) {
        if ($element -is [Management.Automation.Language.CommandParameterAst] -and $element.ParameterName -eq 'Filter') { return $null }
    }
    foreach ($mention in $mentions) { if ($mention.Value -match '(?i)\bWHERE\b') { return $null } }
    return 'Win32_Process without a WHERE clause lists every program''s path and command line'
}

function Find-ScanProcessLists([object[]] $Sources) {
    # Over several sources together, since only one helper may exist in all of them.
    $found = [Collections.Generic.List[string]]::new()
    $helpers = [Collections.Generic.List[string]]::new()
    foreach ($source in $Sources) {
        foreach ($node in (Find-ScanNodes $source.Ast ([Management.Automation.Language.MemberExpressionAst]))) {
            if ((Get-ScanMemberName $node) -ne 'GetProcesses') { continue }
            $problem = Get-ScanHelperProblem $node
            if ($null -eq $problem) {
                $helpers.Add($source.Name + ' ' + (Get-ScanFunction $node).Name)
            } else {
                $found.Add((New-ScanFinding $source $node ('GetProcesses ' + $problem)))
            }
        }
        foreach ($node in (Find-ScanNodes $source.Ast ([Management.Automation.Language.CommandAst]))) {
            $command = Get-ScanCommandName $node
            $problem = $null
            if (@('Get-Process', 'gps', 'ps') -contains $command) {
                $problem = Get-ScanGetProcessProblem $node
                if ($null -ne $problem) { $problem = $command + ' ' + $problem }
            } elseif (@('Get-CimInstance', 'gcim', 'Get-WmiObject', 'gwmi') -contains $command) {
                $problem = Get-ScanProcessQueryProblem $node
            }
            if ($null -ne $problem) { $found.Add((New-ScanFinding $source $node $problem)) }
        }
        # A query kept in a variable first; the tests' strings are data.
        if (-not $source.IsTest) {
            foreach ($node in (Find-ScanQuotedStrings $source.Ast)) {
                if ($node.Value -match '(?i)\bFROM\s+Win32_Process\b' -and $node.Value -notmatch '(?i)\bWHERE\b') {
                    $found.Add((New-ScanFinding $source $node 'a query of Win32_Process without a WHERE clause lists every program''s path and command line'))
                }
            }
        }
    }
    if ($helpers.Count -gt 1) { $found.Add('more than one GetProcesses helper: ' + ($helpers -join '; ')) }
    return [pscustomobject]@{ Findings = $found.ToArray(); Helpers = $helpers.ToArray() }
}

# --- R3 Add-Type, Import-Csv and synthetic input -----------------------------------------------

$script:InputNames = @('SendInput', 'SendKeys', 'SendWait', 'keybd_event', 'mouse_event')
# The assemblies Add-Type -AssemblyName may load in the elevated scripts: ones pwsh ships, so it
# loads them from its own folder and never from the current one. A name joins only when pwsh
# ships it; a test below checks the pwsh running it.
$script:LoadableAssemblies = @('System.IO.Compression.ZipFile', 'System.IO.Compression.FileSystem')

function Get-ScanAddTypeProblem($Command) {
    # $null for Add-Type -AssemblyName (-AN, or a prefix of the name) whose every name is written out
    # and on R3's list, which compiles nothing; else what is wrong.
    $elements = $Command.CommandElements
    $names = 0
    for ($i = 1; $i -lt $elements.Count; $i++) {
        $element = $elements[$i]
        if ($element -is [Management.Automation.Language.VariableExpressionAst] -and $element.Splatted) { return 'with splatted arguments' }
        if ($element -isnot [Management.Automation.Language.CommandParameterAst]) { return 'with a positional argument' }
        $parameter = $element.ParameterName
        if ($parameter -ne 'AN' -and -not 'AssemblyName'.StartsWith($parameter, [StringComparison]::OrdinalIgnoreCase)) { return ('-' + $parameter) }
        $value = $element.Argument
        if ($null -eq $value -and $i + 1 -lt $elements.Count) {
            $i++
            $value = $elements[$i]
        }
        if ($null -eq $value) { return '-AssemblyName without a name' }
        $items = @($value)
        if ($value -is [Management.Automation.Language.ArrayLiteralAst]) { $items = @($value.Elements) }
        foreach ($item in $items) {
            if ($item -isnot [Management.Automation.Language.StringConstantExpressionAst]) { return ('-AssemblyName ' + $item.Extent.Text + ', a name computed at run time') }
            if ($script:LoadableAssemblies -notcontains $item.Value) { return ('-AssemblyName ' + $item.Value + ', which is not on R3''s list') }
            $names++
        }
    }
    if ($names -eq 0) { return 'without -AssemblyName' }
    return $null
}

function Find-ScanBannedCalls($Source, [switch] $Elevated) {
    $found = [Collections.Generic.List[string]]::new()
    foreach ($node in (Find-ScanNodes $Source.Ast ([Management.Automation.Language.CommandAst]))) {
        $command = Get-ScanCommandName $node
        if ($null -eq $command) { continue }
        if ($Elevated -and @('Import-Csv', 'ipcsv') -contains $command) { $found.Add((New-ScanFinding $Source $node $command)) }
        if ($Elevated -and $command -eq 'Add-Type') {
            $problem = Get-ScanAddTypeProblem $node
            if ($null -ne $problem) { $found.Add((New-ScanFinding $Source $node ('Add-Type ' + $problem + ': only -AssemblyName with names on R3''s list passes'))) }
        }
        if ($script:InputNames -contains $command) { $found.Add((New-ScanFinding $Source $node ('synthetic input: ' + $command))) }
    }
    foreach ($node in (Find-ScanNodes $Source.Ast ([Management.Automation.Language.MemberExpressionAst]))) {
        $name = Get-ScanMemberName $node
        if ($null -ne $name -and $script:InputNames -contains $name) { $found.Add((New-ScanFinding $Source $node ('synthetic input: .' + $name))) }
    }
    if (-not $Source.IsTest) {
        foreach ($node in (Find-ScanQuotedStrings $Source.Ast)) {
            if ($node.Value -match '(?i)\b(SendInput|SendKeys|keybd_event|mouse_event)\b') { $found.Add((New-ScanFinding $Source $node ('synthetic input in a string: ' + $Matches[1]))) }
        }
    }
    return ,$found.ToArray()
}

# --- R4 file writes ----------------------------------------------------------------------------

$script:WriteCommands = @('Set-Content', 'sc', 'Add-Content', 'ac', 'Clear-Content', 'clc', 'Out-File', 'Export-Csv', 'epcsv',
    'Export-Clixml', 'Tee-Object', 'tee', 'New-Item', 'ni', 'mkdir', 'md', 'Remove-Item', 'ri', 'rm', 'rmdir', 'del', 'erase',
    'rd', 'Copy-Item', 'cpi', 'cp', 'copy', 'Move-Item', 'mi', 'mv', 'move', 'Rename-Item', 'rni', 'ren', 'Set-Item', 'si',
    'Clear-Item', 'cli', 'New-ItemProperty', 'Set-ItemProperty', 'sp', 'Remove-ItemProperty', 'rp', 'Rename-ItemProperty',
    'rnp', 'Copy-ItemProperty', 'cpp', 'Move-ItemProperty', 'mp', 'Clear-ItemProperty', 'clp', 'Set-Acl', 'Start-Transcript',
    'Compress-Archive', 'Expand-Archive', 'New-TemporaryFile', 'Export-Alias', 'epal', 'Export-FormatData', 'Export-PSSession', 'epsn')
# Start-Process writes a file when it sends the program's output or errors to one.
$script:StartCommands = @('Start-Process', 'start', 'saps')
# [IO.File] and [IO.Directory] may only read.
$script:FileTypes = @('File', 'Directory')
$script:FileReads = @('ReadAllText', 'ReadAllBytes', 'ReadAllLines', 'ReadLines', 'Exists', 'OpenRead', 'GetAttributes',
    'GetLastWriteTime', 'GetLastWriteTimeUtc', 'GetCreationTime', 'GetCreationTimeUtc', 'GetLastAccessTime',
    'GetLastAccessTimeUtc', 'EnumerateFiles', 'EnumerateDirectories', 'EnumerateFileSystemEntries', 'GetFiles',
    'GetDirectories', 'GetFileSystemEntries', 'GetCurrentDirectory')
# Types that open a file for writing, used in any form: [IO.StreamWriter]$f creates the file.
$script:WriterTypes = @('FileStream', 'StreamWriter', 'BinaryWriter')
# Members that write, move or delete, whatever they are called on: files (FileInfo and the like),
# and the registry keys and values the scripts never change.
$script:WriteMembers = @('WriteAllText', 'WriteAllBytes', 'WriteAllLines', 'AppendAllText', 'AppendAllLines', 'AppendText',
    'Create', 'CreateText', 'OpenWrite', 'CreateDirectory', 'CreateSubdirectory', 'MoveTo', 'CopyTo', 'Delete', 'Encrypt',
    'Decrypt', 'SetAccessControl', 'SetAttributes', 'SetLastWriteTime', 'SetLastWriteTimeUtc', 'SetCreationTime',
    'SetCreationTimeUtc', 'CreateSymbolicLink', 'SetValue', 'DeleteValue', 'DeleteSubKey', 'DeleteSubKeyTree', 'CreateSubKey')

function Get-ScanStartProblem($Command) {
    # $null unless Start-Process sends the program's output or errors to a file: by
    # -RedirectStandardOutput or -RedirectStandardError (an unambiguous prefix, or RSO and RSE), or
    # through splatted arguments, which could. -RedirectStandardInput only reads.
    foreach ($element in $Command.CommandElements) {
        if ($element -is [Management.Automation.Language.VariableExpressionAst] -and $element.Splatted) { return 'with splatted arguments, which could redirect to a file' }
        if ($element -isnot [Management.Automation.Language.CommandParameterAst]) { continue }
        $parameter = $element.ParameterName
        $redirects = (@('RSO', 'RSE') -contains $parameter)
        if ($parameter.Length -gt 'RedirectStandard'.Length) {
            foreach ($full in @('RedirectStandardOutput', 'RedirectStandardError')) {
                if ($full.StartsWith($parameter, [StringComparison]::OrdinalIgnoreCase)) { $redirects = $true }
            }
        }
        if ($redirects) { return ('-' + $parameter + ', a redirection to a file') }
    }
    return $null
}

function Get-ScanAtomicPath($Command) {
    # The argument that Write-TextFileAtomic([string]$Path, [string]$Text) (lib.ps1) binds to
    # $Path: -Path's, under any prefix of the name, else the first positional one. $null when there
    # is none, or when splatted arguments hide it.
    $elements = $Command.CommandElements
    $positional = $null
    for ($i = 1; $i -lt $elements.Count; $i++) {
        $element = $elements[$i]
        if ($element -is [Management.Automation.Language.CommandParameterAst]) {
            $value = $element.Argument
            if ($null -eq $value -and $i + 1 -lt $elements.Count) {
                $i++
                $value = $elements[$i]
            }
            if ('Path'.StartsWith($element.ParameterName, [StringComparison]::OrdinalIgnoreCase)) { return $value }
            continue
        }
        if ($element -is [Management.Automation.Language.VariableExpressionAst] -and $element.Splatted) { return $null }
        if ($null -eq $positional) { $positional = $element }
    }
    return $positional
}

function Test-ScanDecisionPath($Node) {
    # Whether Write-TextFileAtomic's path names the decision file, C:\kairo\jobs\<id>.decision.json:
    # a variable named for it ($decisionFile, $script:DecisionPath), or an expression holding a
    # string that ends in .decision.json.
    if ($null -eq $Node) { return $false }
    if ($Node -is [Management.Automation.Language.VariableExpressionAst]) {
        return ($Node.VariablePath.UserPath -match '(?i)(^|:)decision(file|path)\z')
    }
    $strings = @($Node.FindAll({ param($n) $n -is [Management.Automation.Language.StringConstantExpressionAst] -or $n -is [Management.Automation.Language.ExpandableStringExpressionAst] }, $true))
    foreach ($string in $strings) {
        if ($string.Value -match '(?i)\.decision\.json\z') { return $true }
    }
    return $false
}

function Get-ScanEnumName($Node, [string] $Type) {
    # An argument's System.IO enum value when it is written out ([IO.FileMode]::Open, 'Open' or
    # [IO.FileMode]'Open'); $null otherwise.
    if ($Node -is [Management.Automation.Language.MemberExpressionAst] -and $Node -isnot [Management.Automation.Language.InvokeMemberExpressionAst] -and
        $Node.Expression -is [Management.Automation.Language.TypeExpressionAst]) {
        if (Test-ScanIoType $Node.Expression.TypeName.FullName @($Type)) { return (Get-ScanMemberName $Node) }
        return $null
    }
    if ($Node -is [Management.Automation.Language.ConvertExpressionAst] -and (Test-ScanIoType $Node.Type.TypeName.FullName @($Type))) { $Node = $Node.Child }
    if ($Node -is [Management.Automation.Language.StringConstantExpressionAst]) { return $Node.Value }
    return $null
}

function Test-ScanOpenToRead([object[]] $Arguments) {
    # Whether Open's arguments only read: <FileMode> Open, <FileAccess> Read[, <FileShare>], written
    # out. FileInfo.Open(mode) alone opens for reading and writing, and the other modes can create
    # or empty the file.
    return ($Arguments.Count -ge 2 -and (Get-ScanEnumName $Arguments[0] 'FileMode') -eq 'Open' -and (Get-ScanEnumName $Arguments[1] 'FileAccess') -eq 'Read')
}

function Get-ScanOpenProblem($Node) {
    # $null for an Open call that only reads, or for a member named Open that isn't called.
    if ($Node -isnot [Management.Automation.Language.InvokeMemberExpressionAst]) { return $null }
    $arguments = @()
    if ($null -ne $Node.Arguments) { $arguments = @($Node.Arguments) }
    if (Test-ScanOpenToRead $arguments) { return $null }
    return 'that can write: only Open(Open, Read), written out, only reads'
}

function Get-ScanCallByNameProblem([string] $Name, [object[]] $Arguments, [bool] $Wildcard) {
    # $null unless a member called by name writes: one of WriteMembers, or Open with arguments other
    # than Open, Read written out. ForEach-Object calls the one member a wildcard matches, so with
    # $Wildcard one that matches any of them, Open included, counts; .ForEach takes the name as it is.
    if ($Wildcard) {
        $hits = Get-ScanWildcardHits $Name (@($script:WriteMembers) + @('Open'))
        if ($null -ne $hits) {
            if ($hits.Count -eq 0) { return $null }
            return ($Name + ', which matches ' + ($hits -join ', '))
        }
    }
    if ($script:WriteMembers -contains $Name) { return $Name }
    if ($Name -eq 'Open' -and -not (Test-ScanOpenToRead $Arguments)) { return 'Open that can write: only Open(Open, Read), written out, only reads' }
    return $null
}

function Find-ScanFileWrites($Source) {
    $found = [Collections.Generic.List[string]]::new()
    foreach ($node in (Find-ScanNodes $Source.Ast ([Management.Automation.Language.CommandAst]))) {
        $command = Get-ScanCommandName $node
        if ($null -eq $command) { continue }
        if ($script:WriteCommands -contains $command) {
            $found.Add((New-ScanFinding $Source $node $command))
        } elseif ($script:StartCommands -contains $command) {
            $problem = Get-ScanStartProblem $node
            if ($null -ne $problem) { $found.Add((New-ScanFinding $Source $node ($command + ' ' + $problem))) }
        } elseif ($command -eq 'Write-TextFileAtomic') {
            # The decision file's writer, and only for that file: its path must name it.
            if (-not (Test-ScanDecisionPath (Get-ScanAtomicPath $node))) {
                $found.Add((New-ScanFinding $Source $node 'Write-TextFileAtomic on a file other than the decision file'))
            }
        } elseif ($command -eq 'New-Object') {
            for ($i = 1; $i -lt $node.CommandElements.Count; $i++) {
                foreach ($name in (Get-ScanStrings $node.CommandElements[$i])) {
                    if (Test-ScanIoType $name $script:WriterTypes) { $found.Add((New-ScanFinding $Source $node ('New-Object ' + $name))) }
                }
            }
        } elseif ($script:ForEachCommands -contains $command) {
            # The member it calls by name, on each item: ForEach-Object Delete is $_.Delete().
            $call = Get-ScanCall $node 'MemberName' $script:ForEachValued @()
            if ($call.Name -is [Management.Automation.Language.StringConstantExpressionAst]) {
                $problem = Get-ScanCallByNameProblem $call.Name.Value $call.Arguments $true
                if ($null -ne $problem) { $found.Add((New-ScanFinding $Source $node ($command + ' ' + $problem))) }
            }
        }
    }
    foreach ($node in (Find-ScanNodes $Source.Ast ([Management.Automation.Language.FileRedirectionAst]))) {
        $toNull = ($node.Location -is [Management.Automation.Language.VariableExpressionAst] -and $node.Location.VariablePath.UserPath -eq 'null')
        if (-not $toNull) { $found.Add((New-ScanFinding $Source $node ('a redirection to a file: ' + $node.Extent.Text))) }
    }
    # A writer type in any form: [IO.StreamWriter]::new, a conversion, -as, a typed variable or
    # parameter. Type literals are TypeExpressionAst nodes, and conversions and type constraints
    # TypeConstraintAst ones.
    foreach ($node in $Source.Ast.FindAll({ param($n) $n -is [Management.Automation.Language.TypeExpressionAst] -or $n -is [Management.Automation.Language.TypeConstraintAst] }, $true)) {
        $type = $node.TypeName.FullName
        if (Test-ScanIoType $type $script:WriterTypes) { $found.Add((New-ScanFinding $Source $node ('[' + $type + '], a type that opens a file for writing'))) }
    }
    foreach ($node in (Find-ScanNodes $Source.Ast ([Management.Automation.Language.MemberExpressionAst]))) {
        $name = Get-ScanMemberName $node
        if ($null -eq $name) { continue }
        if ($node.Expression -is [Management.Automation.Language.TypeExpressionAst]) {
            $type = $node.Expression.TypeName.FullName
            if ((Test-ScanIoType $type $script:FileTypes) -and $script:FileReads -notcontains $name) {
                $found.Add((New-ScanFinding $Source $node ('[' + $type + ']::' + $name)))
            }
        } elseif ($script:WriteMembers -contains $name) {
            $found.Add((New-ScanFinding $Source $node ('.' + $name)))
        } elseif ($name -eq 'Open') {
            $problem = Get-ScanOpenProblem $node
            if ($null -ne $problem) { $found.Add((New-ScanFinding $Source $node ('.Open ' + $problem))) }
        } elseif ($name -eq 'ForEach' -and $node -is [Management.Automation.Language.InvokeMemberExpressionAst]) {
            # .ForEach('Delete') calls Delete on each item, as .ForEach({ $_.Delete() }) does.
            $arguments = @()
            if ($null -ne $node.Arguments) { $arguments = @($node.Arguments) }
            if ($arguments.Count -gt 0 -and $arguments[0] -is [Management.Automation.Language.StringConstantExpressionAst]) {
                $problem = Get-ScanCallByNameProblem $arguments[0].Value @($arguments | Select-Object -Skip 1) $false
                if ($null -ne $problem) { $found.Add((New-ScanFinding $Source $node ('.ForEach ' + $problem))) }
            }
        }
    }
    return ,$found.ToArray()
}

# --- R5 dot-sourcing safely --------------------------------------------------------------------

function Find-ScanLibraryShape($Source) {
    $found = [Collections.Generic.List[string]]::new()
    $ast = $Source.Ast
    if ($null -ne $ast.ParamBlock) { $found.Add((New-ScanFinding $Source $ast.ParamBlock 'a script param block, which dot-sourcing would bind')) }
    foreach ($block in @($ast.BeginBlock, $ast.ProcessBlock, $ast.DynamicParamBlock)) {
        if ($null -ne $block) { $found.Add((New-ScanFinding $Source $block 'a begin, process or dynamicparam block')) }
    }
    $guard = $null
    $statements = @()
    if ($null -ne $ast.EndBlock) { $statements = @($ast.EndBlock.Statements) }
    for ($i = 0; $i -lt $statements.Count; $i++) {
        $statement = $statements[$i]
        if ($statement -is [Management.Automation.Language.FunctionDefinitionAst]) { continue }
        $isGuard = ($statement -is [Management.Automation.Language.IfStatementAst] -and $statement.Clauses.Count -eq 1 -and
            $null -eq $statement.ElseClause -and $statement.Clauses[0].Item1.Extent.Text -ceq '$MyInvocation.InvocationName -ne ''.''')
        if ($isGuard -and $i -eq $statements.Count - 1) {
            $guard = $statement
            continue
        }
        $found.Add((New-ScanFinding $Source $statement 'a top-level statement outside the guarded command line, which dot-sourcing would run'))
    }
    if ($null -eq $guard) { $found.Add($Source.Name + ': no command line guarded by $MyInvocation.InvocationName -ne ''.'' after the functions') }
    foreach ($node in (Find-ScanNodes $ast ([Management.Automation.Language.ExitStatementAst]))) {
        if ($null -eq $guard -or -not (Test-ScanInside $node $guard) -or $null -ne (Get-ScanFunction $node)) {
            $found.Add((New-ScanFinding $Source $node 'exit outside the guarded command line: a function would end the elevated session'))
        }
    }
    foreach ($node in (Find-ScanNodes $ast ([Management.Automation.Language.NamedAttributeArgumentAst]))) {
        if ($node.ArgumentName -eq 'Mandatory') { $found.Add((New-ScanFinding $Source $node 'a Mandatory parameter, which would prompt')) }
    }
    foreach ($node in (Find-ScanNodes $ast ([Management.Automation.Language.CommandAst]))) {
        if ((Get-ScanCommandName $node) -eq 'Read-Host') { $found.Add((New-ScanFinding $Source $node 'Read-Host, which would prompt')) }
    }
    return ,$found.ToArray()
}

# --- R6 Windows PowerShell 5.1's grammar ---------------------------------------------------------

function Test-ScanFlag($Node, [string] $Name) {
    # A bool property that PowerShell 7's syntax tree has and 5.1's lacks.
    $property = $Node.PSObject.Properties[$Name]
    return ($null -ne $property -and $property.Value -eq $true)
}

function Find-ScanPowerShell7Syntax($Source) {
    $found = [Collections.Generic.List[string]]::new()
    foreach ($node in $Source.Ast.FindAll({ param($n) $true }, $true)) {
        $kind = $node.GetType().Name
        $what = $null
        if ($kind -eq 'TernaryExpressionAst') { $what = '?: (the ternary operator)' }
        elseif ($kind -eq 'PipelineChainAst') { $what = '&& or ||' }
        elseif ($node -is [Management.Automation.Language.BinaryExpressionAst] -and [string]$node.Operator -eq 'QuestionQuestion') { $what = '??' }
        elseif ($node -is [Management.Automation.Language.AssignmentStatementAst] -and [string]$node.Operator -eq 'QuestionQuestionEquals') { $what = '??=' }
        elseif ($node -is [Management.Automation.Language.MemberExpressionAst] -and (Test-ScanFlag $node 'NullConditional')) { $what = '?.' }
        elseif ($node -is [Management.Automation.Language.IndexExpressionAst] -and (Test-ScanFlag $node 'NullConditional')) { $what = '?[' }
        elseif ($node -is [Management.Automation.Language.PipelineAst] -and (Test-ScanFlag $node 'Background')) { $what = '& (a background job)' }
        if ($null -ne $what) { $found.Add((New-ScanFinding $Source $node ($what + ', which PowerShell 5.1 can''t parse'))) }
    }
    foreach ($token in $Source.Tokens) {
        $kind = [string]$token.Kind
        if (($kind -eq 'StringExpandable' -or $kind -eq 'HereStringExpandable') -and $token.Text.Contains('`u{')) {
            $found.Add((New-ScanFinding $Source $token 'a `u{} escape, which PowerShell 5.1 reads as u{}'))
        }
        # A type suffix, before a multiplier or not (10ul, 1ukb); 5.1's own L, D and kb..pb pass.
        if ($kind -eq 'Number' -and $token.Text -match '(?i)(u[lsy]?|[nsy])(kb|mb|gb|tb|pb)?\z') {
            $found.Add((New-ScanFinding $Source $token ('the number ' + $token.Text + ', whose suffix PowerShell 5.1 lacks')))
        }
    }
    return ,$found.ToArray()
}

# --- R7 registry writes --------------------------------------------------------------------------

$script:RegistryWriteCommands = @('Set-ItemProperty', 'sp', 'New-Item', 'ni', 'mkdir', 'md', 'New-ItemProperty',
    'Remove-Item', 'ri', 'rm', 'rmdir', 'del', 'erase', 'rd', 'Remove-ItemProperty', 'rp', 'Rename-ItemProperty', 'rnp',
    'Copy-ItemProperty', 'cpp', 'Move-ItemProperty', 'mp', 'Clear-ItemProperty', 'clp', 'Set-Item', 'si', 'Clear-Item',
    'cli', 'Rename-Item', 'rni', 'ren', 'Copy-Item', 'cpi', 'cp', 'copy', 'Move-Item', 'mi', 'mv', 'move', 'Set-Acl',
    'Invoke-CimMethod', 'icim', 'Invoke-WmiMethod', 'iwmi')
$script:RegistryTools = @('reg', 'reg.exe', 'regedit', 'regedit.exe', 'regedt32', 'regedt32.exe', 'regini', 'regini.exe')
# Commands that run code built from a string.
$script:CodeCommands = @('Invoke-Expression', 'iex')
# lib.ps1's functions that run a program, git or a job with what their caller gives.
$script:LauncherCommands = @('Invoke-Native', 'Invoke-Git', 'Start-KairoJob')
# Shells, which run code given as text (-Command, /c, or what they read on stdin).
$script:ShellPrograms = @('pwsh', 'pwsh.exe', 'powershell', 'powershell.exe', 'cmd', 'cmd.exe')
# Start-Process's program: -FilePath or one of its aliases, else the first positional argument.
# Its parameters that take a value, the common ones included, and its switches.
$script:StartProgramNames = @('FilePath', 'PSPath', 'Path')
$script:StartValued = @('FilePath', 'PSPath', 'Path', 'ArgumentList', 'Args', 'Credential', 'RunAs', 'WorkingDirectory',
    'RedirectStandardError', 'RSE', 'RedirectStandardInput', 'RSI', 'RedirectStandardOutput', 'RSO', 'Verb', 'WindowStyle',
    'Environment') + $script:CommonValued
$script:StartSwitches = @('LoadUserProfile', 'Lup', 'NoNewWindow', 'nnw', 'PassThru', 'Wait', 'UseNewEnvironment', 'Verbose',
    'vb', 'Debug', 'db', 'WhatIf', 'wi', 'Confirm', 'cf')
$script:RegistryWriteMembers = @('SetValue', 'CreateSubKey', 'DeleteValue', 'DeleteSubKey', 'DeleteSubKeyTree', 'SetAccessControl', 'RegWrite', 'RegDelete')
$script:CodeMembers = @('InvokeScript', 'NewScriptBlock', 'AddScript')
# amd-diff.ps1's one load of code at run time: regdiff.ps1's text, which the Mac sends in the prelude.
$script:RegdiffLoad = '. ([scriptblock]::Create($Utf8NoBom.GetString([Convert]::FromBase64String([string]$Pc[''RegdiffB64'']))))'

function Get-ScanLeaf([string] $Name) {
    # A program named by its path counts by its file name (C:\Windows\System32\reg.exe and C:reg.exe
    # are reg.exe), and a cmdlet by its name without a module (Microsoft.PowerShell.Management\New-Item).
    return $Name.Substring($Name.LastIndexOfAny([char[]]@('\', '/', ':')) + 1)
}

function Get-ScanRegistryMemberProblem([string] $Name, [bool] $Wildcard) {
    # $null unless a member called by name is a registry write member. ForEach-Object calls the one
    # member a wildcard matches, so with $Wildcard one that matches any of them counts; .ForEach and
    # an index take the name as it is.
    if ($Wildcard) {
        $hits = Get-ScanWildcardHits $Name $script:RegistryWriteMembers
        if ($null -ne $hits) {
            if ($hits.Count -eq 0) { return $null }
            return ($Name + ', which matches ' + ($hits -join ', '))
        }
    }
    if ($script:RegistryWriteMembers -contains $Name) { return $Name }
    return $null
}

function Get-ScanRunTypeProblem([string] $TypeName) {
    # $null unless a type name is System.Diagnostics.Process or ProcessStartInfo, which start
    # programs, or WMI's class type ([wmiclass], System.Management.ManagementClass), whose methods
    # can write the registry: with its namespace, part of it or none (using namespace), or as an array.
    if ($TypeName -match '^((System\.)?Diagnostics\.)?(Process|ProcessStartInfo)(\[\])?\z') { return 'a type that starts a program' }
    if ($TypeName -match '^(wmiclass|((System\.)?Management\.)?ManagementClass)(\[\])?\z') { return 'WMI''s class type, whose methods can write the registry' }
    return $null
}

function Get-ScanStartProgramProblem($Command) {
    # $null when Start-Process (start, saps) runs a program written as a constant that isn't a shell;
    # else what is wrong. Its program is -FilePath's value (or -PSPath's or -Path's, under any
    # prefix), else the first positional argument; splatted arguments could name any program.
    foreach ($element in $Command.CommandElements) {
        if ($element -is [Management.Automation.Language.VariableExpressionAst] -and $element.Splatted) { return 'with splatted arguments, which could name any program' }
    }
    $program = (Get-ScanCall $Command $script:StartProgramNames $script:StartValued $script:StartSwitches).Name
    if ($program -isnot [Management.Automation.Language.StringConstantExpressionAst]) {
        $text = 'none'
        if ($null -ne $program) { $text = $program.Extent.Text }
        return ('with a program that isn''t a constant: ' + $text)
    }
    if ($script:ShellPrograms -contains (Get-ScanLeaf $program.Value)) { return ($program.Value + ', a shell that runs code given as text') }
    return $null
}

function Test-ScanRegdiffLoad($Command) {
    # Whether a command is amd-diff.ps1's dot-sourcing of regdiff.ps1's text, written exactly so.
    return ($Command.Extent.Text -ceq $script:RegdiffLoad)
}

function Test-ScanScriptBlockType([string] $TypeName) {
    return ($TypeName -match '^((System\.)?Management\.Automation\.)?ScriptBlock\z')
}

function Get-ScanRegistryTool([string] $Text) {
    # The first word of a string whose leaf names a registry tool, or $null. Words end at white
    # space, quotes and the separators of PowerShell's and cmd's command lines.
    foreach ($word in [regex]::Split($Text, '[\s"''`&|;<>(),=]+')) {
        if ($word.Length -gt 0 -and $script:RegistryTools -contains (Get-ScanLeaf $word)) { return $word }
    }
    return $null
}

function Find-ScanRegistryWrites($Source) {
    $found = [Collections.Generic.List[string]]::new()
    $loads = [Collections.Generic.List[object]]::new()
    foreach ($node in (Find-ScanNodes $Source.Ast ([Management.Automation.Language.CommandAst]))) {
        $command = $node.GetCommandName()
        if ($null -eq $command) {
            if (Test-ScanRegdiffLoad $node) {
                $loads.Add($node)
            } else {
                $found.Add((New-ScanFinding $Source $node ('a command whose name is computed at run time: ' + $node.Extent.Text)))
            }
            continue
        }
        $leaf = Get-ScanLeaf $command
        if ($script:RegistryWriteCommands -contains $leaf -or $script:RegistryTools -contains $leaf) { $found.Add((New-ScanFinding $Source $node $command)) }
        if ($script:CodeCommands -contains $leaf) { $found.Add((New-ScanFinding $Source $node ($command + ', which runs code built from a string'))) }
        if ($script:LauncherCommands -contains $leaf) { $found.Add((New-ScanFinding $Source $node ($command + ', a lib.ps1 function that runs what its caller gives'))) }
        if ($script:ShellPrograms -contains $leaf) { $found.Add((New-ScanFinding $Source $node ($command + ', a shell that runs code given as text'))) }
        if ($script:StartCommands -contains $leaf) {
            $problem = Get-ScanStartProgramProblem $node
            if ($null -ne $problem) { $found.Add((New-ScanFinding $Source $node ($command + ' ' + $problem))) }
        }
        if ($script:ForEachCommands -contains $leaf) {
            # The member it calls by name on each item: ForEach-Object SetValue 'x' 1 is $_.SetValue('x', 1).
            $call = Get-ScanCall $node 'MemberName' $script:ForEachValued @()
            if ($call.Name -is [Management.Automation.Language.StringConstantExpressionAst]) {
                $problem = Get-ScanRegistryMemberProblem $call.Name.Value $true
                if ($null -ne $problem) { $found.Add((New-ScanFinding $Source $node ($command + ' ' + $problem + ', a write member called by name'))) }
            }
        }
        if ($leaf -eq 'New-Object') {
            for ($i = 1; $i -lt $node.CommandElements.Count; $i++) {
                foreach ($typeName in (Get-ScanStrings $node.CommandElements[$i])) {
                    $problem = Get-ScanRunTypeProblem $typeName
                    if ($null -ne $problem) { $found.Add((New-ScanFinding $Source $node ('New-Object ' + $typeName + ', ' + $problem))) }
                }
            }
        }
    }
    foreach ($node in (Find-ScanNodes $Source.Ast ([Management.Automation.Language.MemberExpressionAst]))) {
        $name = Get-ScanMemberName $node
        if ($null -eq $name) {
            $found.Add((New-ScanFinding $Source $node ('a member name computed at run time: ' + $node.Extent.Text)))
        } elseif ($script:RegistryWriteMembers -contains $name) {
            $found.Add((New-ScanFinding $Source $node ('.' + $name)))
        } elseif ($script:CodeMembers -contains $name) {
            $found.Add((New-ScanFinding $Source $node ('.' + $name + ', which runs code built from a string')))
        } elseif ($name -eq 'Create' -and $node.Expression -is [Management.Automation.Language.TypeExpressionAst] -and
            (Test-ScanScriptBlockType $node.Expression.TypeName.FullName)) {
            $inLoad = $false
            foreach ($load in $loads) { if (Test-ScanInside $node $load) { $inLoad = $true } }
            if (-not $inLoad) { $found.Add((New-ScanFinding $Source $node ('[scriptblock]::Create, which runs code built from a string: ' + $node.Extent.Text))) }
        } elseif ($name -eq 'OpenSubKey') {
            $arguments = @()
            if ($node -is [Management.Automation.Language.InvokeMemberExpressionAst] -and $null -ne $node.Arguments) { $arguments = @($node.Arguments) }
            $readOnly = ($arguments.Count -eq 2 -and $arguments[1] -is [Management.Automation.Language.VariableExpressionAst] -and
                $arguments[1].VariablePath.UserPath -eq 'false')
            if (-not $readOnly) { $found.Add((New-ScanFinding $Source $node ('OpenSubKey without $false as its second and last argument: ' + $node.Extent.Text))) }
        } elseif ($name -eq 'ForEach' -and $node -is [Management.Automation.Language.InvokeMemberExpressionAst]) {
            # .ForEach('SetValue', 'x', 1) calls SetValue on each item, as .ForEach({ $_.SetValue('x', 1) }) does.
            $arguments = @()
            if ($null -ne $node.Arguments) { $arguments = @($node.Arguments) }
            if ($arguments.Count -gt 0 -and $arguments[0] -is [Management.Automation.Language.StringConstantExpressionAst]) {
                $problem = Get-ScanRegistryMemberProblem $arguments[0].Value $false
                if ($null -ne $problem) { $found.Add((New-ScanFinding $Source $node ('.ForEach ' + $problem + ', a write member called by name'))) }
            }
        }
    }
    # An index that names a write member, as $key.PSObject.Methods['SetValue'] does to call it by
    # name; on anything, since an index doesn't show what it indexes.
    foreach ($node in (Find-ScanNodes $Source.Ast ([Management.Automation.Language.IndexExpressionAst]))) {
        foreach ($indexName in (Get-ScanStrings $node.Index)) {
            if ($script:RegistryWriteMembers -contains $indexName) {
                $found.Add((New-ScanFinding $Source $node ('[''' + $indexName + '''], a write member called by name: ' + $node.Extent.Text)))
            }
        }
    }
    # Process, ProcessStartInfo and [wmiclass] in any form: a type literal, a conversion, -as, a typed
    # variable or parameter (New-Object's type name is checked with the commands).
    foreach ($node in $Source.Ast.FindAll({ param($n) $n -is [Management.Automation.Language.TypeExpressionAst] -or $n -is [Management.Automation.Language.TypeConstraintAst] }, $true)) {
        $type = $node.TypeName.FullName
        $problem = Get-ScanRunTypeProblem $type
        if ($null -ne $problem) { $found.Add((New-ScanFinding $Source $node ('[' + $type + '], ' + $problem))) }
    }
    # Strings of every kind, bare words included: a registry tool by name or path.
    foreach ($node in $Source.Ast.FindAll({ param($n) $n -is [Management.Automation.Language.StringConstantExpressionAst] -or $n -is [Management.Automation.Language.ExpandableStringExpressionAst] }, $true)) {
        $tool = Get-ScanRegistryTool $node.Value
        if ($null -ne $tool) { $found.Add((New-ScanFinding $Source $node ('a registry tool in a string: ' + $tool))) }
    }
    # StdRegProv, in any token but a comment: a string, a bare word, a member or a type.
    foreach ($token in $Source.Tokens) {
        if ([string]$token.Kind -ne 'Comment' -and $token.Text -match '(?i)StdRegProv') { $found.Add((New-ScanFinding $Source $token ('StdRegProv, WMI''s registry class: ' + $token.Text))) }
    }
    return ,$found.ToArray()
}

# --- The files -----------------------------------------------------------------------------------

$script:AllFiles = @(Get-ChildItem -LiteralPath $script:ToolsDir -Recurse -File -Filter '*.ps1' | Sort-Object FullName | ForEach-Object { Read-ScanFile $_.FullName })
$script:BenchFiles = @($script:AllFiles | Where-Object { $_.Name -match '^tools/pc/bench/[^/]+\.ps1\z' })
$script:ElevatedFiles = @($script:AllFiles | Where-Object { $_.Name -match '^tools/pc/bench/[^/]+\.ps1\z' -or $_.Name -match '^tools/mac/remote/[^/]+\.ps1\z' })
$script:ElevatedBenchFiles = @($script:AllFiles | Where-Object { $_.Name -match '^tools/pc/bench/[^/]+\.ps1\z' -or $_.Name -match '^tools/mac/remote/bench[^/]*\.ps1\z' })
$script:RegistryFiles = @($script:AllFiles | Where-Object { $_.Name -eq 'tools/pc/bench/regdiff.ps1' -or $_.Name -eq 'tools/mac/remote/amd-diff.ps1' })

function Assert-ScanClean([string[]] $Findings, [string] $What) {
    if (@($Findings).Count -gt 0) { throw ($What + ': ' + (@($Findings) -join ' | ')) }
}

function Get-ScanFindings([scriptblock] $Scan, [string] $Snippet) {
    # A rule's findings for one snippet, as a flat array of strings, however the rule returns them.
    $out = [Collections.Generic.List[string]]::new()
    foreach ($item in @(& $Scan $Snippet)) {
        foreach ($inner in @($item)) { if ($null -ne $inner) { $out.Add([string]$inner) } }
    }
    return ,$out.ToArray()
}

function Assert-ScanFlags([scriptblock] $Scan, [string[]] $Snippets, [string] $Expect) {
    # Each snippet must give at least one finding, and the first must match $Expect.
    foreach ($snippet in $Snippets) {
        $findings = Get-ScanFindings $Scan $snippet
        if ($findings.Count -eq 0) { throw ('not flagged: ' + $snippet) }
        Assert-Match $Expect $findings[0] ('the finding for ' + $snippet)
    }
}

function Assert-ScanPasses([scriptblock] $Scan, [string[]] $Snippets) {
    foreach ($snippet in $Snippets) {
        Assert-ScanClean (Get-ScanFindings $Scan $snippet) ('flagged: ' + $snippet)
    }
}

Test-Case 'the file sets hold the scripts the rules are for' {
    $bench = @($script:BenchFiles | ForEach-Object { $_.Name }) -join ','
    Assert-Equal 'tools/pc/bench/ab-stats.ps1,tools/pc/bench/bench-rules.ps1,tools/pc/bench/encoder-usage.ps1,tools/pc/bench/pm-stats.ps1,tools/pc/bench/regdiff.ps1' $bench 'the bench scripts'
    Assert-Equal 'tools/mac/remote/amd-diff.ps1,tools/pc/bench/regdiff.ps1' (@($script:RegistryFiles | ForEach-Object { $_.Name }) -join ',') 'the registry readers'
    Assert-True (@($script:ElevatedFiles | Where-Object { $_.Name -eq 'tools/mac/remote/lib.ps1' }).Count -eq 1) 'lib.ps1 is an elevated script'
    Assert-True (@($script:AllFiles | Where-Object { $_.Name -eq 'tools/mac/remote/status.ps1' }).Count -eq 1) 'status.ps1 is scanned'
    Assert-True (@($script:AllFiles | Where-Object { $_.Name -eq 'tools/pc/bench/tests/scans.tests.ps1' -and $_.IsTest }).Count -eq 1) 'this file is scanned, as a test'
    Assert-True ($script:AllFiles.Count -ge 20) ('every script: ' + $script:AllFiles.Count)
}

# --- R1 --------------------------------------------------------------------------------------------

# R2's one helper, which R1 must pass too.
$script:Helper = @'
function Get-ProcessIdAndName {
    $list = [Collections.Generic.List[object]]::new()
    foreach ($process in [Diagnostics.Process]::GetProcesses()) {
        try { $list.Add([pscustomobject]@{ Id = [long]$process.Id; Name = [string]$process.ProcessName }) } finally { $process.Dispose() }
    }
    return ,$list.ToArray()
}
'@
$script:R1 = { param($Text) Find-ScanModuleMembers (ConvertTo-ScanSource $Text) }

Test-Case 'R1 the bench scripts read no member that lists modules or reads a command line' {
    foreach ($source in $script:BenchFiles) { Assert-ScanClean (Find-ScanModuleMembers $source) $source.Name }
}

Test-Case 'R1 flags whatever would give a bench script a Process object' {
    Assert-ScanFlags $script:R1 @(
        'Get-Process -Name game',
        'gps -Id 4',
        'ps game',
        'Get-Process -Name game | Select-Object Id',
        'Microsoft.PowerShell.Management\Get-Process -Name game',
        '[Diagnostics.Process]::GetProcessById(4)',
        '[System.Diagnostics.Process]::GetProcessesByName(''game'')',
        '$p = $type::GetProcessById(4)'
    ) '^snippet\.ps1:1: \.?(Get-Process|gps|ps|GetProcessById|GetProcessesByName), which gives Process objects: Get-ProcessIdAndName gives names$'
}

Test-Case 'R1 flags a getter, and a wildcard property argument, that read a banned member' {
    Assert-ScanFlags $script:R1 @('$p.get_MainModule().FileName', '$p.get_Path()', '$p.GET_COMMANDLINE()') '(?i)^snippet\.ps1:1: \.get_(MainModule|Path|CommandLine)\(\)$'
    Assert-ScanFlags $script:R1 @(
        '$all | Select-Object *',
        '$all | Select-Object P*',
        '$all | Select-Object p*',
        '$all | Format-List *',
        '$all | Select-Object -Property Id, ''Pa?h''',
        '$all | Sort-Object -Property [M]ainModule',
        '$all | Format-Table Id, Comm*',
        '$all | Select-Object ''[P'''
    ) '^snippet\.ps1:1: (Select-Object|Format-List|Sort-Object|Format-Table) \S+, which matches [A-Za-z, ]+$'
}

Test-Case 'R1 flags a process''s Path, MainModule or CommandLine in every form' {
    Assert-ScanFlags $script:R1 @(
        '$p = Get-Thing; $p.Path',
        '$p.MainModule.FileName',
        '$p.''Modules''',
        '$p.Company',
        '$p.CommandLine',
        '$p.PSObject.Properties[''Path''].Value',
        '$all | Select-Object -ExpandProperty Path',
        '$all | Select-Object Id, ProductVersion',
        '$all | ForEach-Object Description',
        '$all | Sort-Object -Property FileVersion'
    ) '^snippet\.ps1:1: '
    Assert-ScanFlags $script:R1 @('$name = ''Path''; $p.$name', '$p."Pa$x"') 'computed at run time'
}

Test-Case 'R1 flags the property Where-Object names and the member ForEach-Object calls' {
    # The name is -Property's or -MemberName's value, else the first positional argument, after the
    # values that -Value, -EA and the like take; Where-Object's -In is a switch.
    Assert-ScanFlags $script:R1 @(
        '$all | Where-Object Path -like ''*x*''',
        '$all | ? CommandLine -eq ''x''',
        '$all | where -Property MainModule -Value $null -NE',
        '$all | Where-Object -Prop:Company -EQ -Value x',
        '$all | Where-Object -Value x Description -EQ',
        '$all | Where-Object -EA Stop Path -eq 1',
        '$all | Where-Object -In Path ''a'', ''b''',
        '$all | Where-Object P* -eq 1',
        '$all | ForEach-Object Path',
        '$all | % -MemberName MainModule',
        '$all | foreach -MemberName:Product',
        '$all | ForEach-Object -ErrorAction Stop CommandLine',
        '$all | ForEach-Object Comm*'
    ) '^snippet\.ps1:1: (Where-Object|\?|where|ForEach-Object|%|foreach) (Path|CommandLine|MainModule|Company|Description|Product|P\*, which matches .+|Comm\*, which matches CommandLine)$'
}

Test-Case 'R1 passes type literals, parameters named Path and other members' {
    # [Environment]::CommandLine is a static member on a type literal: this process's own command line.
    Assert-ScanPasses $script:R1 @(
        '[IO.Path]::GetFullPath(''x'')',
        '[System.IO.Path]::Combine(''a'', ''b'')',
        '[Environment]::CommandLine',
        '$p.Id; $p.ProcessName; $p.Dispose()',
        'Join-Path -Path ''a'' -ChildPath ''b''',
        'Get-ChildItem -Path x -Filter *.ps1',
        '$h[''Name'']',
        '$all | Select-Object -Property Id, Name',
        '$all | Select-Object -Property Id, Na*',
        '$p.get_Id(); $p.get_ProcessName()',
        '[Environment]::get_CommandLine()',
        '# $p.Path in a comment',
        '''$p.Path in a string''',
        $script:Helper
    )
}

Test-Case 'R1 passes the values Where-Object compares and the arguments ForEach-Object passes' {
    Assert-ScanPasses $script:R1 @(
        '$runs | Where-Object Name -like ''*Version*''',
        '$lines | ForEach-Object Trim ''*''',
        '$runs | Where-Object tag -like ''p*''',
        '$runs | ? Status -like ''Pro*''',
        '$runs | where Name -notlike ''*''',
        '$runs | Where-Object Name -eq ''Path''',
        '$runs | Where-Object -Property Name -Like -Value ''Pro*''',
        '$runs | Where-Object -Value ''Path'' -Property Name -EQ',
        '$runs | Where-Object -Property Name ''Path'' -EQ',
        '$runs | Where-Object -EA SilentlyContinue Name -like ''C*''',
        '$runs | Where-Object { $_.Name -like ''P*'' }',
        '$lines | % Split ''Path''',
        '$lines | foreach Replace ''Path'' ''x''',
        '$lines | ForEach-Object -MemberName Trim -ArgumentList ''P*''',
        '$lines | ForEach-Object { $_.Trim() }'
    )
}

# --- R2 --------------------------------------------------------------------------------------------

$script:R2 ={ param($Text) (Find-ScanProcessLists @(ConvertTo-ScanSource $Text)).Findings }

Test-Case 'R2 every script lists processes only through the one helper, or by name or id' {
    $result = Find-ScanProcessLists $script:AllFiles
    Assert-ScanClean $result.Findings 'tools/**/*.ps1'
    Assert-Equal 'tools/pc/bench/encoder-usage.ps1 Get-ProcessIdAndName' ($result.Helpers -join '; ') 'the one helper'
    # The by-name lookups that stay allowed are seen and passed, so the rule isn't vacuous.
    $lookups = 0
    foreach ($source in $script:AllFiles) {
        foreach ($node in (Find-ScanNodes $source.Ast ([Management.Automation.Language.CommandAst]))) {
            if ($node.GetCommandName() -eq 'Get-Process') { $lookups++ }
        }
    }
    Assert-True ($lookups -ge 4) ('Get-Process lookups seen: ' + $lookups)
}

Test-Case 'R2 flags GetProcesses outside the helper, an unfiltered Get-Process and a Win32_Process list' {
    Assert-ScanFlags $script:R2 @('$all = [Diagnostics.Process]::GetProcesses()') 'GetProcesses outside a function'
    Assert-ScanFlags $script:R2 @('function F { [Diagnostics.Process]::GetProcesses() | ForEach-Object { $_.Id } }') 'GetProcesses outside a foreach'
    Assert-ScanFlags $script:R2 @($script:Helper.Replace('[string]$process.ProcessName', '[string]$process.Path')) 'reading more of a process'
    Assert-ScanFlags $script:R2 @($script:Helper.Replace('$list.Add([pscustomobject]', '$list.Add($process); $list.Add([pscustomobject]')) 'reading more of a process'
    Assert-ScanFlags $script:R2 @($script:Helper.Replace('Name = [string]$process.ProcessName', 'Name = [string]$process.ProcessName; Started = 1')) 'returning more than'
    Assert-ScanFlags $script:R2 @(($script:Helper + "`n" + $script:Helper.Replace('Get-ProcessIdAndName', 'Get-Second'))) 'more than one GetProcesses helper'
    Assert-ScanFlags $script:R2 @(
        'Get-Process',
        'Get-Process -ErrorAction SilentlyContinue | Select-Object Id',
        'gps',
        'Get-Process *',
        'Get-Process -Name ''*''',
        'Get-Process @splat',
        'Microsoft.PowerShell.Management\Get-Process',
        'Microsoft.PowerShell.Management\Get-Process -Name *'
    ) '^snippet\.ps1:1: (Get-Process|gps) '
    Assert-ScanFlags $script:R2 @('Get-Process -Name ''game'' -Module', 'Get-Process -Id 4 -FileVersionInfo') 'which lists modules'
    Assert-ScanFlags $script:R2 @(
        'Get-CimInstance -ClassName Win32_Process',
        'Get-WmiObject Win32_Process | Select-Object ProcessId',
        '$q = "SELECT ExecutablePath FROM Win32_Process"; Get-CimInstance -Query $q'
    ) 'Win32_Process without a WHERE clause'
}

Test-Case 'R2 passes the helper and lookups by name or id' {
    Assert-ScanPasses $script:R2 @(
        $script:Helper,
        '$logonUi = [bool](Get-Process -Name ''LogonUI'' -ErrorAction SilentlyContinue)',
        'Get-Process LogonUI',
        'Get-Process -Name ''kairo*'', ''testbed'' -ErrorAction SilentlyContinue',
        'Get-Process -Id $PID',
        '$q = "SELECT ExecutablePath FROM Win32_Process WHERE Handle = ''{0}''" -f 4; Get-CimInstance -Query $q',
        'Get-CimInstance -Query ("SELECT ProcessId FROM Win32_Process WHERE Handle = ''{0}''" -f 4)',
        'Get-CimInstance -ClassName Win32_Process -Filter "ProcessId = 4"',
        'Get-CimInstance -ClassName Win32_Processor',
        '[Diagnostics.Process]::GetProcessesByName(''kairo-devrun'')',
        '''[Diagnostics.Process]::GetProcesses() in a string'''
    )
}

# --- R3 --------------------------------------------------------------------------------------------

$script:R3 = { param($Text) Find-ScanBannedCalls (ConvertTo-ScanSource $Text) -Elevated }

Test-Case 'R3 in the elevated scripts no Import-Csv, and Add-Type only to load a listed assembly; no synthetic input anywhere' {
    $elevated = @($script:ElevatedFiles | ForEach-Object { $_.Name })
    foreach ($source in $script:AllFiles) {
        Assert-ScanClean (Find-ScanBannedCalls $source -Elevated:($elevated -contains $source.Name)) $source.Name
    }
}

Test-Case 'R3 flags Add-Type in the elevated scripts, unless it is -AssemblyName with listed names' {
    Assert-ScanFlags $script:R3 @(
        'Add-Type -TypeDefinition $code',
        'Microsoft.PowerShell.Utility\Add-Type -TypeDefinition $code',
        'Add-Type -MemberDefinition $signature -Name Native -Namespace Kairo',
        'Add-Type -Path $dll',
        'Add-Type -Path System.IO.Compression.ZipFile',
        'Add-Type -LiteralPath C:\kairo\helper.dll',
        'Add-Type -TypeDefinition $code -OutputAssembly $dll',
        'Add-Type -AssemblyName System.IO.Compression.ZipFile -OutputAssembly $dll',
        'Add-Type -AssemblyName System.IO.Compression.ZipFile -PassThru',
        'Add-Type @splat',
        'Add-Type -AssemblyName System.IO.Compression.ZipFile @splat',
        'Add-Type $code',
        'Add-Type -AssemblyName $name',
        'Add-Type -AssemblyName "System.IO.Compression.$name"',
        'Add-Type -AssemblyName (''System.IO.Compression.'' + ''ZipFile'')',
        'Add-Type -AssemblyName System.IO.Compression.ZipFile, $name',
        'Add-Type -AssemblyName C:\Users\Public\helper.dll',
        'Add-Type -AssemblyName helper',
        'Add-Type -AssemblyName System.Helper',
        'Add-Type -AN System.IO.Compression.ZipFile, helper',
        'Add-Type -AssemblyName',
        'Add-Type'
    ) '^snippet\.ps1:1: Add-Type .+: only -AssemblyName with names on R3''s list passes$'
    # Each finding says what is wrong.
    $zip = 'Add-Type -AssemblyName System.IO.Compression.ZipFile'
    Assert-ScanFlags $script:R3 @('Add-Type -TypeDefinition $code', ($zip + ' -OutputAssembly $dll')) '^snippet\.ps1:1: Add-Type -(TypeDefinition|OutputAssembly): '
    Assert-ScanFlags $script:R3 @('Add-Type @splat', ($zip + ' @splat')) '^snippet\.ps1:1: Add-Type with splatted arguments: '
    Assert-ScanFlags $script:R3 @('Add-Type $code') '^snippet\.ps1:1: Add-Type with a positional argument: '
    Assert-ScanFlags $script:R3 @('Add-Type -AssemblyName $name', ($zip + ', $name')) '^snippet\.ps1:1: Add-Type -AssemblyName \$name, a name computed at run time: '
    Assert-ScanFlags $script:R3 @('Add-Type -AssemblyName helper', 'Add-Type -AssemblyName C:\Users\Public\helper.dll') '^snippet\.ps1:1: Add-Type -AssemblyName \S+, which is not on R3''s list: '
    Assert-ScanFlags $script:R3 @('Add-Type -AssemblyName') '^snippet\.ps1:1: Add-Type -AssemblyName without a name: '
    Assert-ScanFlags $script:R3 @('Add-Type') '^snippet\.ps1:1: Add-Type without -AssemblyName: '
}

Test-Case 'R3 passes Add-Type -AssemblyName with names on its list, which compiles nothing' {
    Assert-ScanPasses $script:R3 @(
        # The FFmpeg deploy's line (tools/mac/remote/ffmpeg.ps1), which unpacks the pinned zip.
        '    Add-Type -AssemblyName System.IO.Compression.ZipFile',
        'Microsoft.PowerShell.Utility\Add-Type -AssemblyName ''System.IO.Compression.ZipFile''',
        'Add-Type -AN "System.IO.Compression.FileSystem"',
        'Add-Type -Assembly:System.IO.Compression.ZipFile',
        'Add-Type -assemblyname system.io.compression.zipfile',
        'Add-Type -AssemblyName System.IO.Compression.ZipFile, System.IO.Compression.FileSystem'
    )
}

Test-Case 'R3''s assemblies ship with pwsh, which resolves them by name among its own' {
    if ($PSVersionTable.PSEdition -ne 'Core') {
        [Console]::Out.WriteLine('note: Windows PowerShell 5.1 loads these from the GAC; R3''s list is checked under pwsh')
        return
    }
    $runtime = [IO.Path]::GetFullPath([Runtime.InteropServices.RuntimeEnvironment]::GetRuntimeDirectory()).TrimEnd([char]'\', [char]'/')
    foreach ($name in $script:LoadableAssemblies) {
        $assembly = [Reflection.Assembly]::Load([Reflection.AssemblyName]::new($name))
        Assert-Equal $name $assembly.GetName().Name ('pwsh resolves ' + $name)
        Assert-Equal $runtime ([IO.Path]::GetDirectoryName($assembly.Location)) ($name + '''s folder')
    }
}

Test-Case 'R3 flags Import-Csv and synthetic input' {
    Assert-ScanFlags $script:R3 @(
        'Import-Csv -LiteralPath $file',
        'ipcsv x.csv',
        'Microsoft.PowerShell.Utility\Import-Csv -LiteralPath $file'
    ) '^snippet\.ps1:1: (Import-Csv|ipcsv)$'
    Assert-ScanFlags $script:R3 @('Kairo.Input\SendInput 1 $inputs 40') '^snippet\.ps1:1: synthetic input: SendInput$'
    Assert-ScanFlags $script:R3 @(
        '[User32]::SendInput(1, $inputs, 40)',
        '[System.Windows.Forms.SendKeys]::SendWait(''x'')',
        '(New-Object -ComObject WScript.Shell).SendKeys(''x'')',
        '$code = ''[DllImport("user32.dll")] public static extern uint SendInput(uint n, IntPtr p, int s);'''
    ) 'synthetic input'
    # Outside the elevated scripts, Add-Type passes, the bootstrap's included; synthetic input never does.
    Assert-ScanClean (Find-ScanBannedCalls (ConvertTo-ScanSource 'Add-Type -TypeDefinition $DisplayConfigCode -Language CSharp -IgnoreWarnings')) 'Add-Type in the bootstrap'
    Assert-Equal 1 (Find-ScanBannedCalls (ConvertTo-ScanSource '$shell.SendKeys(''x'')')).Count 'SendKeys outside the elevated scripts'
}

Test-Case 'R3 passes other commands, comments, and the word in a test''s strings' {
    Assert-ScanPasses $script:R3 @(
        'ConvertFrom-Json -InputObject $text',
        '$text | ConvertFrom-Csv',
        'Add-TypeName x',
        '# never SendInput or Add-Type',
        '$s.Send($x)'
    )
    Assert-ScanClean (Find-ScanBannedCalls (ConvertTo-ScanSource '$banned = @(''SendInput'', ''keybd_event'')' -IsTest) -Elevated) 'a test''s strings'
}

# --- R4 --------------------------------------------------------------------------------------------

$script:R4 = { param($Text) Find-ScanFileWrites (ConvertTo-ScanSource $Text) }

Test-Case 'R4 the elevated bench scripts write no file' {
    foreach ($source in $script:ElevatedBenchFiles) { Assert-ScanClean (Find-ScanFileWrites $source) $source.Name }
}

Test-Case 'R4 flags writes by cmdlet, redirection and .NET' {
    Assert-ScanFlags $script:R4 @(
        'Set-Content -LiteralPath $f -Value $t',
        '$t | Out-File $f',
        'Add-Content $f $t',
        'New-Item -ItemType File $f',
        'Remove-Item $f',
        'Move-Item $a $b',
        'Set-ItemProperty -Path $key -Name x -Value 1',
        'Export-Csv -InputObject $x -Path $f',
        '$t > out.txt',
        '$t >> $f',
        'Get-Thing 2> errors.txt',
        '[IO.File]::WriteAllText($f, $t)',
        '[System.IO.File]::Delete($f)',
        '[IO.File]::Move($a, $b)',
        '[IO.Directory]::CreateDirectory($d)',
        '[IO.StreamWriter]::new($f)',
        'New-Object -TypeName System.IO.FileStream -ArgumentList $f, 2',
        '$info.MoveTo($b)',
        '$info.Delete()',
        '$key.SetValue(''x'', 1)'
    ) '^snippet\.ps1:1: '
    Assert-ScanFlags $script:R4 @(
        'Microsoft.PowerShell.Management\Set-Content -LiteralPath $f -Value $t',
        'Microsoft.PowerShell.Utility\Out-File -FilePath $f -InputObject $t'
    ) '^snippet\.ps1:1: (Set-Content|Out-File)$'
    Assert-ScanFlags $script:R4 @('using namespace System.IO' + "`n" + '[File]::WriteAllText($f, $t)') '^snippet\.ps1:2: \[File\]::WriteAllText$'
}

Test-Case 'R4 flags Start-Process sending a program''s output or errors to a file' {
    Assert-ScanFlags $script:R4 @(
        'Start-Process -FilePath $exe -RedirectStandardOutput (Join-Path $logs ''pm.out'') -Wait',
        'Start-Process $exe -RedirectStandardError $err -NoNewWindow',
        'Start-Process $exe -RedirectStandardOutput:$f',
        'start $exe -RedirectStandardO $f',
        'saps $exe -RSE $f',
        'Start-Process $exe -rso $f',
        'Microsoft.PowerShell.Management\Start-Process $exe -RedirectStandardOutput $f'
    ) '^snippet\.ps1:1: (Start-Process|start|saps) -(RedirectStandard[A-Za-z]+|RSO|RSE|rso), a redirection to a file$'
    Assert-ScanFlags $script:R4 @('Start-Process @splat') '^snippet\.ps1:1: Start-Process with splatted arguments'
}

Test-Case 'R4 flags Create, OpenWrite, an Open that can write, and the writer types in any form' {
    Assert-ScanFlags $script:R4 @(
        '[IO.FileInfo]::new($f).Create().Dispose()',
        '$info.Create()',
        '$info.OpenWrite()'
    ) '^snippet\.ps1:1: \.(Create|OpenWrite)$'
    Assert-ScanFlags $script:R4 @(
        '$info.Open([IO.FileMode]::Create)',
        '$info.Open([IO.FileMode]::Open)',
        '$info.Open()',
        '$info.Open(''Append'', ''Write'')',
        '$info.Open([System.IO.FileMode]::Open, [IO.FileAccess]::ReadWrite, [IO.FileShare]::Read)',
        '$info.Open([IO.FileMode]::OpenOrCreate, [IO.FileAccess]::Read)',
        '$info.Open([IO.FileMode]::Truncate, ''Write'')',
        '$info.Open($mode, $access)',
        '(Get-Item $f).open(''Open'', ''Write'')'
    ) '^snippet\.ps1:1: \.Open that can write'
    Assert-ScanFlags $script:R4 @(
        '$w = [IO.StreamWriter]$f',
        '$w = [System.IO.StreamWriter]($f)',
        '$w = $f -as [IO.StreamWriter]',
        '[IO.FileStream] $s = $f',
        'function F([IO.BinaryWriter] $w) { $w }',
        '$w = [IO.StreamWriter[]]@($f)',
        '$w = [System.IO.BinaryWriter]::new($s)'
    ) '^snippet\.ps1:1: \[[A-Za-z.]+(\[\])?\], a type that opens a file for writing$'
    Assert-ScanFlags $script:R4 @('using namespace System.IO' + "`n" + '$w = [StreamWriter]$f') '^snippet\.ps1:2: \[StreamWriter\], a type that opens a file for writing$'
}

Test-Case 'R4 flags members called by name: ForEach-Object''s member and .ForEach''s first argument' {
    Assert-ScanFlags $script:R4 @(
        'Get-ChildItem $jobs -Filter ''*.decision.json'' | Sort-Object LastWriteTime -Descending | Select-Object -Skip 5 | ForEach-Object Delete',
        '(Get-ChildItem $jobs -Filter ''*.decision.json'').ForEach(''Delete'')',
        'Get-Item $f | ForEach-Object Open Create',
        'Get-Item $f | ForEach-Object -MemberName Create',
        'Get-Item $f | % MoveTo $b',
        'Get-Item $f | foreach Delete',
        'Get-Item $f | ForEach-Object -MemberName OpenWrite',
        'Get-Item $f | ForEach-Object -M:CopyTo $b',
        'Get-Item $f | ForEach-Object -ErrorAction Stop Delete',
        'Get-Item $f | ForEach-Object Del*',
        'Get-Item $f | ForEach-Object Ope?',
        'Get-Item $f | ForEach-Object Open',
        'Get-Item $f | ForEach-Object Open Open Write',
        'Get-Item $f | ForEach-Object Open -ArgumentList Append, Write',
        '$files.ForEach(''MoveTo'', $b)',
        '$files.ForEach(''Open'', ''Open'', ''ReadWrite'')',
        '$files.forEach(''Open'')'
    ) ('^snippet\.ps1:1: (ForEach-Object|%|foreach|\.ForEach) (Delete|Create|MoveTo|OpenWrite|CopyTo|Del\*, which matches Delete.*|' +
        'Ope\?, which matches Open|Open that can write: only Open\(Open, Read\), written out, only reads)$')
}

Test-Case 'R4 lets Write-TextFileAtomic write only the decision file, named by its path' {
    Assert-ScanFlags $script:R4 @(
        'Write-TextFileAtomic $f $t',
        'Write-TextFileAtomic -Path (Join-Path $Kairo.Jobs ''next.json'') -Text $t',
        'Write-TextFileAtomic (Join-Path $Kairo.Logs ''bench.json'') $decisionJson',
        'Write-TextFileAtomic -Path (Join-Path $env:ProgramData ''x.ps1'') -Text ''# decision''',
        'Write-TextFileAtomic -Text $decisionFile $f',
        'Write-TextFileAtomic -Text $t -Path $decisionJson',
        'Write-TextFileAtomic -Path (Join-Path $Kairo.Jobs ''decision.txt'') -Text $t',
        'Write-TextFileAtomic -Path ($decisionFile + ''.ps1'') -Text $t',
        'Write-TextFileAtomic @splat',
        'Write-TextFileAtomic $decisionFile @rest',
        'Write-TextFileAtomic -Text $t'
    ) '^snippet\.ps1:1: Write-TextFileAtomic on a file other than the decision file$'
}

Test-Case 'R4 passes reads, console output and the decision file' {
    Assert-ScanPasses $script:R4 @(
        '[IO.File]::ReadAllBytes($f)',
        '[IO.File]::Exists($f)',
        '[IO.FileInfo]::new($f).Length',
        '[IO.Path]::GetFullPath($f)',
        '[IO.StreamReader]::new($f).ReadToEnd()',
        '$info.OpenRead()',
        '$info.Open([IO.FileMode]::Open, [IO.FileAccess]::Read)',
        '$info.Open(''Open'', ''Read'', ''ReadWrite'')',
        '$info.Open([IO.FileMode]''Open'', [System.IO.FileAccess]::Read)',
        '$state.Open',
        'Start-Process -FilePath $exe -ArgumentList $a -Wait -NoNewWindow -RedirectStandardInput $in',
        '[Console]::Out.WriteLine($t)',
        '[Console]::Error.WriteLine($t)',
        '$null = Get-Thing 2> $null',
        'Get-Thing 2>&1',
        '$t.Replace(''a'', ''b'')',
        '[scriptblock]::Create($text)',
        '$files | ForEach-Object Length',
        '$files | % Name',
        '$files | ForEach-Object { $_.Length }',
        '$lines | ForEach-Object Trim ''Delete''',
        'Get-Item $f | ForEach-Object Open Open Read',
        'Get-Item $f | ForEach-Object -MemberName Open -ArgumentList Open, Read',
        '$files.ForEach(''Open'', [IO.FileMode]::Open, [IO.FileAccess]::Read)',
        '$files.ForEach(''Length'')',
        '$files.ForEach(''Del*'')',
        '$files.ForEach({ $_.Length })',
        'Write-TextFileAtomic (Join-Path $Kairo.Jobs ($id + ''.decision.json'')) $json',
        'Write-TextFileAtomic -Path $decisionFile -Text $json',
        'Write-TextFileAtomic -Text $json -Path (Join-Path $Kairo.Jobs "$id.decision.json")',
        'Write-TextFileAtomic -T $json $script:DecisionPath',
        'Write-TextFileAtomic -P:$decisionFile -Text $json'
    )
}

# --- R5 --------------------------------------------------------------------------------------------

$script:Library = @'
function Get-Thing([string] $Name) {
    if ($Name.Length -eq 0) { throw 'no name' }
    return $Name
}
if ($MyInvocation.InvocationName -ne '.') {
    Set-StrictMode -Version 3.0
    $code = 0
    try { [Console]::Out.WriteLine((Get-Thing $args[0])) } catch { $code = 2 }
    exit $code
}
'@
$script:R5 = { param($Text) Find-ScanLibraryShape (ConvertTo-ScanSource $Text) }

Test-Case 'R5 the bench scripts are libraries with a guarded command line' {
    foreach ($source in $script:BenchFiles) { Assert-ScanClean (Find-ScanLibraryShape $source) $source.Name }
}

Test-Case 'R5 flags what dot-sourcing would run, exits and prompts' {
    Assert-ScanFlags $script:R5 @(('$x = 1' + "`n" + $script:Library), ($script:Library + "`n" + 'Set-StrictMode -Version 3.0')) 'outside the guarded command line'
    Assert-ScanFlags $script:R5 @($script:Library.Replace('throw ''no name''', 'exit 2')) 'exit outside the guarded command line'
    Assert-ScanFlags $script:R5 @(('param([string] $Csv)' + "`n" + $script:Library)) 'a script param block'
    Assert-ScanFlags $script:R5 @($script:Library.Replace('function Get-Thing([string] $Name) {', 'function Get-Thing { param([Parameter(Mandatory)] [string] $Name)')) 'a Mandatory parameter'
    Assert-ScanFlags $script:R5 @(
        $script:Library.Replace('return $Name', 'return (Read-Host ''name'')'),
        $script:Library.Replace('return $Name', 'return (Microsoft.PowerShell.Utility\Read-Host ''name'')')
    ) 'Read-Host, which would prompt$'
    Assert-ScanFlags $script:R5 @($script:Library.Replace('-ne ''.''', '-ne ''&''')) 'outside the guarded command line'
    Assert-ScanFlags $script:R5 @(($script:Library -split "`n")[0..3] -join "`n") 'no command line guarded'
}

Test-Case 'R5 passes functions and the guarded command line' {
    Assert-ScanPasses $script:R5 @($script:Library, ('# a comment first' + "`n" + $script:Library))
}

# --- R6 --------------------------------------------------------------------------------------------

$script:R6 = { param($Text) Find-ScanPowerShell7Syntax (ConvertTo-ScanSource $Text) }

Test-Case 'R6 every script keeps to Windows PowerShell 5.1''s grammar' {
    foreach ($source in $script:AllFiles) { Assert-ScanClean (Find-ScanPowerShell7Syntax $source) $source.Name }
}

Test-Case 'R6 flags PowerShell 7''s operators, escapes and number suffixes' {
    Assert-ScanFlags $script:R6 @(
        '$x = $a ? 1 : 2',
        'Get-Thing && Get-Other',
        'Get-Thing || Get-Other',
        '$x = $a ?? 1',
        '$a ??= 1',
        '${a}?.Name',
        '${a}?[0]',
        'Get-Thing &',
        '"`u{2013}"',
        '$x = 10u',
        '$x = 5s',
        '$x = 1n',
        '$x = 0x1Fuy',
        '$x = 10ul',
        '$x = 0xFFul',
        '$x = 10UL',
        '$x = 1ukb',
        '$x = 1sKB'
    ) 'PowerShell 5.1'
}

Test-Case 'R6 passes the 5.1 forms' {
    Assert-ScanPasses $script:R6 @(
        'if ($a) { $x = 1 } else { $x = 2 }',
        'Get-Thing; if ($?) { Get-Other }',
        '$x = $a -and $b',
        '$all | ? { $_ } | where { $_ }',
        '$a.Name; $a[0]',
        '& { 1 }; & $command',
        '"`n`t"',
        '$x = 10; $y = 10L; $z = 1kb; $w = 0x1F; $v = 2.5d; $u = 1e5; $t = 1PB; $s = 0x1b',
        '''$a ?? 1 in a string'''
    )
}

# --- R7 --------------------------------------------------------------------------------------------

$script:R7 = { param($Text) Find-ScanRegistryWrites (ConvertTo-ScanSource $Text) }

Test-Case 'R7 finds none of its forms in the registry readers, and sees their read-only opens and their one load' {
    foreach ($source in $script:RegistryFiles) { Assert-ScanClean (Find-ScanRegistryWrites $source) $source.Name }
    # Their read-only opens are seen and passed, so the rule isn't vacuous; so is amd-diff.ps1's one
    # load of regdiff.ps1's text.
    $opens = 0
    $loads = 0
    foreach ($source in $script:RegistryFiles) {
        foreach ($node in (Find-ScanNodes $source.Ast ([Management.Automation.Language.MemberExpressionAst]))) {
            if ((Get-ScanMemberName $node) -eq 'OpenSubKey') { $opens++ }
        }
        foreach ($node in (Find-ScanNodes $source.Ast ([Management.Automation.Language.CommandAst]))) {
            if (Test-ScanRegdiffLoad $node) { $loads++ }
        }
    }
    Assert-True ($opens -ge 5) ('OpenSubKey calls seen: ' + $opens)
    Assert-Equal 1 $loads 'loads of regdiff.ps1''s text seen'
}

Test-Case 'R7 flags writes by cmdlet, registry tool and .NET member, OpenSubKey without $false, and member names computed at run time' {
    Assert-ScanFlags $script:R7 @(
        'Set-ItemProperty -LiteralPath ''HKCU:\Software\AMD\DVR'' -Name DvrEnabled -Value 0',
        'New-Item -Path ''HKCU:\Software\Kairo''',
        'New-ItemProperty -Path $key -Name x -Value 1',
        'Remove-Item -LiteralPath ''HKCU:\Software\AMD'' -Recurse',
        'Remove-ItemProperty -Path $key -Name x',
        'sp HKCU:\Software\AMD x 1',
        'Microsoft.PowerShell.Management\Set-ItemProperty -Path $key -Name x -Value 1',
        'ri $key',
        'reg add HKCU\Software\AMD /v x /d 1',
        '& ''C:\Windows\System32\reg.exe'' delete HKCU\Software\AMD /f',
        'regedit /s settings.reg',
        'Start-Process -FilePath reg.exe -ArgumentList ''add HKCU\Software\AMD /v x /d 1''',
        'cmd /c "reg add HKCU\Software\AMD /v x /d 1"',
        '$key.SetValue(''DvrEnabled'', 0)',
        '[Microsoft.Win32.Registry]::SetValue(''HKEY_CURRENT_USER\Software\AMD'', ''x'', 1)',
        '$key.CreateSubKey(''x'')',
        '$key.DeleteValue(''x'')',
        '$key.DeleteSubKeyTree(''x'', $false)',
        '$key.SetAccessControl($acl)',
        '$key.OpenSubKey(''x'', $true)',
        '$key.OpenSubKey(''x'', $writable)',
        '$key.OpenSubKey(''x'', [Microsoft.Win32.RegistryKeyPermissionCheck]::ReadWriteSubTree)',
        '$key.OpenSubKey(''x'', $false, [Security.AccessControl.RegistryRights]::FullControl)',
        '$key.OpenSubKey(''x'')',
        '$open = $key.OpenSubKey',
        '$key.$method(''x'', 1)'
    ) '^snippet\.ps1:1: '
    # A registry tool run as a command is reported as the command, before the strings that name it.
    Assert-ScanFlags $script:R7 @(
        'reg add HKCU\Software\AMD /v x /d 1',
        'regedit /s settings.reg',
        'REGINI.EXE changes.txt',
        '& ''C:\Windows\System32\reg.exe'' delete HKCU\Software\AMD /f'
    ) '^snippet\.ps1:1: (reg|regedit|REGINI\.EXE|C:\\Windows\\System32\\reg\.exe)$'
}

Test-Case 'R7 flags the cmdlet aliases si, clp, rni and cpi, and the members DeleteSubKey, RegWrite and RegDelete' {
    Assert-ScanFlags $script:R7 @(
        'si HKCU:\Software\AMD\x 1',
        'clp HKCU:\Software\AMD -Name x',
        'rni HKCU:\Software\AMD\x y',
        'cpi HKCU:\Software\AMD\x HKCU:\Software\AMD\y'
    ) '^snippet\.ps1:1: (si|clp|rni|cpi)$'
    Assert-ScanFlags $script:R7 @(
        '$key.DeleteSubKey(''x'')',
        '[Microsoft.Win32.Registry]::CurrentUser.DeleteSubKey(''Software\AMD'', $false)',
        '(New-Object -ComObject WScript.Shell).RegWrite(''HKCU\Software\AMD\x'', 1, ''REG_DWORD'')',
        '$shell.regwrite(''HKCU\Software\AMD\x'', 1)',
        '$shell.RegDelete(''HKCU\Software\AMD\x'')'
    ) '(?i)^snippet\.ps1:1: \.(DeleteSubKey|RegWrite|RegDelete)$'
}

Test-Case 'R7 flags the write members called by name: ForEach-Object''s member, .ForEach''s first argument and an index' {
    Assert-ScanFlags $script:R7 @(
        '$machine | ForEach-Object CreateSubKey ''SOFTWARE\AMD\x''',
        '$machine | % SetValue ''x'' 1',
        '$key | foreach -MemberName DeleteValue ''x''',
        '$key | ForEach-Object -M:DeleteSubKeyTree ''x''',
        '$key | ForEach-Object -ErrorAction Stop SetAccessControl $acl',
        '$key | Microsoft.PowerShell.Core\ForEach-Object DeleteSubKey ''x''',
        '$shell | ForEach-Object RegWrite ''HKCU\Software\AMD\x'' 1',
        '$shell | ForEach-Object -MemberName regdelete -ArgumentList ''HKCU\Software\AMD\x'''
    ) ('(?i)^snippet\.ps1:1: (\S+\\)?(ForEach-Object|%|foreach) ' +
        '(CreateSubKey|SetValue|DeleteValue|DeleteSubKeyTree|SetAccessControl|DeleteSubKey|RegWrite|RegDelete), a write member called by name$')
    # ForEach-Object calls the one member a wildcard matches.
    Assert-ScanFlags $script:R7 @(
        '$key | ForEach-Object SetV*',
        '$key | % Delete?ubKey ''x''',
        '$key | ForEach-Object Create[S]ubKey ''x'''
    ) '^snippet\.ps1:1: (ForEach-Object|%) \S+, which matches (SetValue|DeleteSubKey|CreateSubKey), a write member called by name$'
    Assert-ScanFlags $script:R7 @(
        '@($machine).ForEach(''DeleteSubKeyTree'', ''SOFTWARE\AMD'')',
        '$keys.forEach(''setvalue'', ''x'', 1)',
        '$shells.ForEach(''RegWrite'', ''HKCU\Software\AMD\x'', 1)'
    ) '(?i)^snippet\.ps1:1: \.ForEach (DeleteSubKeyTree|SetValue|RegWrite), a write member called by name$'
    Assert-ScanFlags $script:R7 @(
        '$key.PSObject.Methods[''SetValue''].Invoke(''x'', 1)',
        '$key.psobject.members[''createsubkey''].Invoke(''x'')',
        '$methods = $key.PSObject.Methods; $methods[''DeleteValue''].Invoke(''x'')'
    ) '(?i)^snippet\.ps1:1: \[''(SetValue|CreateSubKey|DeleteValue)''\], a write member called by name: '
}

Test-Case 'R7 flags a registry tool named in any string: quoted, expandable, bare, joined to a path or in a command line' {
    Assert-ScanFlags $script:R7 @(
        '$RegExe = Join-Path $env:SystemRoot ''System32\reg.exe''',
        '$RegExe = "$env:SystemRoot\System32\reg.exe"',
        '$arguments = ''/c reg add HKCU\Software\AMD''',
        '$line = "echo x&reg add HKCU\Software\AMD /v $name /d 1 /f"',
        'Get-Thing reg add HKCU\Software\AMD',
        '$tool = ''REGEDIT.EXE''',
        '$tool = "regini"',
        '$tool = ''C:reg.exe''',
        '$tool = "x;regedt32"',
        ('$tool = @''' + "`n" + 'regedt32.exe' + "`n" + '''@')
    ) '^snippet\.ps1:1: a registry tool in a string: \S+$'
}

Test-Case 'R7 splits a string''s words at white space, both quotes, & | ; < > ( ) , = and the backtick' {
    Assert-ScanFlags $script:R7 @(
        ('$tool = ''x' + [char]9 + 'reg'''),
        '$tool = ''"reg"''',
        '$tool = "x''reg"',
        '$tool = ''x&reg''',
        '$tool = ''x|reg''',
        '$tool = ''x;reg''',
        '$tool = ''x<reg''',
        '$tool = ''x>reg''',
        '$tool = ''(reg)''',
        '$tool = ''x,reg''',
        '$tool = ''x=reg''',
        '$tool = ''x`reg'''
    ) '^snippet\.ps1:1: a registry tool in a string: reg$'
}

Test-Case 'R7 flags commands whose names are computed at run time, and Invoke-Expression, [scriptblock]::Create, InvokeScript, NewScriptBlock and AddScript' {
    Assert-ScanFlags $script:R7 @(
        '& "$env:SystemRoot\System32\reg.exe" add HKCU\Software\AMD /v x /d 1 /f',
        '$RegExe = Join-Path $env:SystemRoot $name; & $RegExe add HKCU\Software\AMD',
        '& (Join-Path $env:SystemRoot $name) add HKCU\Software\AMD',
        '. $script',
        '& $block',
        '. ([scriptblock]::Create($text))',
        '& ([scriptblock]::Create($Utf8NoBom.GetString([Convert]::FromBase64String([string]$Pc[''RegdiffB64'']))))',
        '. ([scriptblock]::Create($Utf8NoBom.GetString([Convert]::FromBase64String([string]$Pc[''RegdiffB64''])) + $more))'
    ) '^snippet\.ps1:1: a command whose name is computed at run time: '
    Assert-ScanFlags $script:R7 @(
        'Invoke-Expression ''Set-ItemProperty -Path HKCU:\Software\AMD -Name x -Value 1''',
        'iex $text',
        'Microsoft.PowerShell.Utility\Invoke-Expression $text'
    ) '^snippet\.ps1:1: (\S+\\)?(Invoke-Expression|iex), which runs code built from a string$'
    Assert-ScanFlags $script:R7 @(
        '$ExecutionContext.InvokeCommand.InvokeScript(''Set-ItemProperty x'')',
        '$ExecutionContext.InvokeCommand.NewScriptBlock($text)',
        '$sb = [scriptblock]::Create($text); $sb.Invoke()',
        '[System.Management.Automation.ScriptBlock]::Create($text)',
        '[ScriptBlock]::create($text)'
    ) '^snippet\.ps1:1: .+, which runs code built from a string'
    Assert-ScanFlags $script:R7 @(
        '[powershell]::Create().AddScript($text).Invoke()',
        '$ps.addscript(''Set-ItemProperty -Path HKCU:\Software\AMD -Name x -Value 1'', $true)'
    ) '(?i)^snippet\.ps1:1: \.AddScript, which runs code built from a string$'
}

Test-Case 'R7 excuses only the [scriptblock]::Create inside amd-diff.ps1''s exact load, not one beside it' {
    Assert-ScanFlags $script:R7 @(
        ($script:RegdiffLoad + "`n" + '[scriptblock]::Create($text)'),
        ($script:RegdiffLoad + "`n" + '$sb = [scriptblock]::Create($Pc[''Extra'']); $sb.Invoke()')
    ) '^snippet\.ps1:2: \[scriptblock\]::Create, which runs code built from a string: '
    Assert-ScanFlags $script:R7 @(('[scriptblock]::Create($text)' + "`n" + $script:RegdiffLoad)) '^snippet\.ps1:1: \[scriptblock\]::Create, which runs code built from a string: '
}

Test-Case 'R7 flags pwsh, powershell and cmd as commands, by name or path, with or without .exe' {
    Assert-ScanFlags $script:R7 @(
        'pwsh -NoProfile -Command ''Set-ItemProperty -Path HKCU:\Software\AMD -Name x -Value 1''',
        '$text | pwsh -Command -',
        'powershell -c $text',
        'PowerShell.exe -EncodedCommand $b64',
        '& ''C:\Program Files\PowerShell\7\pwsh.exe'' -c $text',
        'cmd /c "echo x&reg add HKCU\Software\AMD /v $name /d 1 /f"',
        'cmd /c reg add HKCU\Software\AMD',
        'CMD.EXE /c $line'
    ) '(?i)^snippet\.ps1:1: (.*[\\/])?(pwsh|powershell|cmd)(\.exe)?, a shell that runs code given as text$'
}

Test-Case 'R7 flags Start-Process with splatted arguments, or whose program isn''t a constant or is a shell' {
    # Its program is -FilePath's value (or -PSPath's or -Path's, under any prefix), else the first
    # positional argument, after the values of the parameters that take one.
    Assert-ScanFlags $script:R7 @(
        'Start-Process -FilePath $RegExe -ArgumentList ''add'', ''HKCU\Software\AMD'', ''/v'', ''x'', ''/d'', ''1'', ''/f'' -Wait',
        'Start-Process "$env:SystemRoot\System32\reg.exe" -ArgumentList ''add HKCU\Software\AMD /v x /d 1''',
        'Start-Process -FilePath $cmd -ArgumentList ''/c reg add HKCU\Software\AMD''',
        'start $exe',
        'saps (Join-Path $env:SystemRoot $name) ''add HKCU\Software\AMD''',
        'Start-Process -Wait -FilePath:$exe',
        'Start-Process -WindowStyle Hidden $exe',
        'Start-Process -ArgumentList ''x'' $exe',
        'Start-Process -Path $exe',
        'Start-Process -PSPath $exe notepad.exe',
        'Start-Process -Pat $exe notepad.exe',
        'Microsoft.PowerShell.Management\Start-Process $exe',
        'Start-Process'
    ) '^snippet\.ps1:1: (\S+\\)?(Start-Process|start|saps) with a program that isn''t a constant: '
    Assert-ScanFlags $script:R7 @('Start-Process @splat', 'Start-Process notepad.exe @rest') '^snippet\.ps1:1: Start-Process with splatted arguments, which could name any program$'
    Assert-ScanFlags $script:R7 @(
        'Start-Process cmd -ArgumentList ''/c'', $text',
        'Start-Process -FilePath ''C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe'' -ArgumentList ''-c'', $text',
        'start pwsh.exe $text',
        'saps -Wait CMD.EXE $text'
    ) '(?i)^snippet\.ps1:1: (Start-Process|start|saps) (.*[\\/])?(pwsh|powershell|cmd)(\.exe)?, a shell that runs code given as text$'
}

Test-Case 'R7 flags System.Diagnostics.Process and ProcessStartInfo in any form' {
    Assert-ScanFlags $script:R7 @(
        '[Diagnostics.Process]::Start($RegExe, ''add HKCU\Software\AMD /v x /d 1 /f'')',
        '[System.Diagnostics.Process]::Start($psi)',
        '$p = [Diagnostics.Process]::new(); $p.StartInfo.FileName = $exe; $null = $p.Start()',
        '$psi = [System.Diagnostics.ProcessStartInfo]::new($exe, $arguments)',
        '$psi = [Diagnostics.ProcessStartInfo]@{ FileName = $exe; Arguments = $a }',
        '$psi = $settings -as [Diagnostics.ProcessStartInfo]',
        'function F([Diagnostics.Process] $p) { $p.Start() }',
        '[diagnostics.process[]] $all = @()'
    ) '(?i)^snippet\.ps1:1: \[(System\.)?Diagnostics\.Process(StartInfo)?(\[\])?\], a type that starts a program$'
    Assert-ScanFlags $script:R7 @('using namespace System.Diagnostics' + "`n" + '[Process]::Start($exe)') '^snippet\.ps1:2: \[Process\], a type that starts a program$'
    Assert-ScanFlags $script:R7 @(
        '$psi = New-Object System.Diagnostics.ProcessStartInfo',
        '$p = New-Object -TypeName Diagnostics.Process',
        '$psi = Microsoft.PowerShell.Utility\New-Object -TypeName ''System.Diagnostics.ProcessStartInfo'' -ArgumentList $exe'
    ) '^snippet\.ps1:1: New-Object (System\.)?Diagnostics\.Process(StartInfo)?, a type that starts a program$'
}

Test-Case 'R7 flags lib.ps1''s Invoke-Native, Invoke-Git and Start-KairoJob' {
    Assert-ScanFlags $script:R7 @(
        'Invoke-Native -Exe $RegExe -Arguments @(''add'')',
        'Invoke-Native (Join-Path $env:SystemRoot $name) @(''add'')',
        '$r = Invoke-Git @(''status'')',
        'Invoke-Git $gitArgs',
        '$run = Start-KairoJob (@{ id = ''x''; cmd = @($exe, ''add'', ''HKCU\Software\AMD''); max_seconds = 10 } | ConvertTo-Json -Compress)',
        'Start-KairoJob $jobText'
    ) '^snippet\.ps1:1: (Invoke-Native|Invoke-Git|Start-KairoJob), a lib\.ps1 function that runs what its caller gives$'
}

Test-Case 'R7 flags WMI: Invoke-CimMethod, Invoke-WmiMethod, StdRegProv in any token but a comment, and [wmiclass] in any form' {
    Assert-ScanFlags $script:R7 @(
        'Invoke-CimMethod -ClassName StdRegProv -MethodName SetDWORDValue -Arguments @{ sSubKeyName = ''Software\AMD''; sValueName = ''x''; uValue = 1 }',
        'icim -ClassName StdRegProv -MethodName SetDWORDValue',
        'Invoke-WmiMethod -Class StdRegProv -Name SetDWORDValue',
        'iwmi -Class StdRegProv -Name SetDWORDValue'
    ) '^snippet\.ps1:1: (Invoke-CimMethod|icim|Invoke-WmiMethod|iwmi)$'
    Assert-ScanFlags $script:R7 @(
        '$class = Get-CimClass -ClassName StdRegProv -Namespace root/default',
        '$path = ''root\default:StdRegProv''',
        '$name = "stdregprov"',
        '$StdRegProv = 1'
    ) '(?i)^snippet\.ps1:1: StdRegProv, WMI''s registry class: '
    Assert-ScanFlags $script:R7 @(
        '([wmiclass]$path).SetDWORDValue(2147483649, ''Software\AMD'', ''x'', 1)',
        '([wmiclass]''root\default:StdRegProv'').SetDWORDValue(2147483649, ''Software\AMD'', ''x'', 1)',
        '$class = $path -as [WMICLASS]',
        '[System.Management.ManagementClass] $class = $path',
        '$class = [Management.ManagementClass]::new($path)'
    ) '(?i)^snippet\.ps1:1: \[(wmiclass|(System\.)?Management\.ManagementClass)\], WMI''s class type, whose methods can write the registry$'
    Assert-ScanFlags $script:R7 @('$class = New-Object System.Management.ManagementClass $path') '^snippet\.ps1:1: New-Object System\.Management\.ManagementClass, WMI''s class type, whose methods can write the registry$'
}

Test-Case 'R7 passes read-only opens, reads, other members, Start-Process with a constant program, and the words in strings and comments' {
    Assert-ScanPasses $script:R7 @(
        '$key.OpenSubKey(''Software\AMD'', $false)',
        '[Microsoft.Win32.RegistryKey]::OpenBaseKey([Microsoft.Win32.RegistryHive]::LocalMachine, [Microsoft.Win32.RegistryView]::Registry64).OpenSubKey(''SOFTWARE\AMD'', $FALSE)',
        '$key.GetValue(''x'', $null, [Microsoft.Win32.RegistryValueOptions]::DoNotExpandEnvironmentNames)',
        '$key.GetValueNames(); $key.GetSubKeyNames(); $key.GetValueKind(''x''); $key.Dispose()',
        'Get-ItemProperty -LiteralPath ''HKLM:\SOFTWARE\AMD\DVR'' -Name InstantReplayEnabled',
        'Get-ChildItem -LiteralPath ''HKCU:\Software\AMD''',
        '$map.Remove(''x''); $list.Add(1); $set.Contains(''x'')',
        'Start-Process -FilePath ''notepad.exe'' -ArgumentList ''--register'', ''regular''',
        'start notepad.exe -Wait',
        'saps -WindowStyle Hidden ''C:\Windows\notepad.exe'' ''/A''',
        'Start-Process -Path notepad.exe $x',
        'Start-Process -Wait -FilePath:notepad.exe $x',
        '$files | ForEach-Object Length',
        '$keys | ForEach-Object GetValue ''x''',
        '$keys | ForEach-Object Get*',
        '$lines | ForEach-Object Trim ''SetValue''',
        '$keys.ForEach(''GetValueNames'')',
        '$keys.ForEach(''Set*'')',
        '$key.PSObject.Methods[''GetValue'']',
        '$o.PSObject.Properties[''Name'']',
        '[Diagnostics.Stopwatch]::StartNew()',
        '''Set-ItemProperty and $key.SetValue in a string''',
        '# $key.SetValue(''x'', 1) in a comment',
        '# reg add HKCU\Software\AMD, StdRegProv and regedit.exe in a comment',
        '$text = ''the registry, regdiff.ps1, REG_SZ, a region, HKCU:\Software\AMD and C:\regs''',
        '$text = "Registry: $name"',
        'New-Object -ComObject ''Schedule.Service''',
        '[Security.Cryptography.RandomNumberGenerator]::Create()',
        $script:RegdiffLoad
    )
}

Complete-BenchTests
