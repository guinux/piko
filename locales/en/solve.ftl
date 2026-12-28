# The transaction planner: why a request has no solution (`piko_db::solve`).
#
# English is the source language. Each message renders exactly as the `Display` of the
# `piko-db` type it describes, and `piko-db`'s tests compare the two.
#
# Every value is a string a frontend already escaped: a package name with its version, the name
# of a repository, or a `%DEPENDS%` entry, verbatim. A package in a sentence is one of the
# `solve-candidate-` messages, unless the sentence states its origin.

## Candidate: how a package prints in the messages below, with its origin.

solve-candidate-installed = { $package } (installed)
solve-candidate-repository = { $package } ({ $repository })
solve-candidate-file = { $package } (file)
solve-candidate-unknown = <unknown>

## Fact: one clause of the unsatisfiable core.

solve-fact-requested = { $package } was requested
solve-fact-excluded = { $package } cannot be selected
solve-fact-must-remain = { $package } is installed and must remain
solve-fact-requires = { $package } requires { $relation }
solve-fact-conflicts = { $package } conflicts with { $other }
solve-fact-replaces = { $package } replaces { $replaced }
# $reason names the list and the pattern that matched, as pacman.conf spells them.
solve-fact-ignored = { $candidate } would satisfy { $relation }, but it is ignored ({ $reason })
solve-fact-no-version = nothing satisfies { $relation }; the closest candidate is { $nearest }
solve-fact-chose = { $chosen } was chosen to satisfy { $relation }, which { $package } requires
solve-fact-same-name = { $first } and { $second } are versions of the same package

## Shape: what kind of failure the core describes. A frontend prints it after "Error:".

solve-shape-unsatisfied = nothing satisfies { $relation }
solve-shape-ignored-only = every candidate satisfying { $relation } is ignored
solve-shape-chosen-provider = { $chosen } was chosen to satisfy { $relation }, and leaves no solution
solve-shape-conflict = { $first } and { $second } cannot both be installed
solve-shape-removal = removing { $package } would leave the system unsatisfied
solve-shape-unclassified = the requested transaction has no solution

## Remedy: one change that leaves the request solvable. A frontend prints it after "Try:".

solve-remedy-drop-target = drop { $package } from the transaction
solve-remedy-allow-removal = let { $package } be removed
solve-remedy-choose-other = take { $provider } for { $relation } instead
solve-remedy-unignore = allow { $package }, which { $reason } covers

## Target and pattern failures: why a target the user named resolved to nothing.

solve-target-invalid = { $target } is not a valid dependency string
solve-target-not-found = no package satisfying { $target } was found in any configured repository
solve-target-not-found-nearest = no package satisfying { $target } was found in any configured repository; the closest candidate is { $nearest }
solve-target-ignored = every package satisfying { $target } is ignored
solve-pattern-not-found = no package or group matching { $pattern } was found in any configured repository
solve-pattern-not-installed = no installed package or group matches { $pattern }
solve-pattern-too-broad = { $pattern } matches more than { $limit } packages
solve-pattern-ignored = every package matching { $pattern } is ignored
solve-pattern-versioned = { $target } is a glob pattern with a version requirement
solve-not-installed = no installed package or group named { $name }
solve-package-not-installed = package { $name } is not installed
solve-breaks-dependencies = the transaction would break dependencies of installed packages
solve-install-breaks = installing { $satisfier } { $version } breaks { $relation }, which { $package } requires
solve-removal-breaks = removing { $satisfier } breaks { $relation }, which { $package } requires
solve-breaks-more = { $count ->
        [one] 1 more broken dependency is not listed
       *[other] { $count } more broken dependencies are not listed
    }
solve-lost-file-candidate = the universe lost a package file candidate

## Plan notes: what a plan decided that its steps do not show. The CLI prints one after "Warning:"
## or "Note:". The wordings of the ignored changes are libalpm's.

# $details is one of the lines below, or several joined by solve-note-join.
solve-note-detailed = { $note } ({ $details })
solve-note-join = { $head }; { $tail }
# $reason names the list and the pattern that matched, as pacman.conf spells them.
solve-note-ignored-by = { $reason }
# $pattern is the pattern as the user typed it.
solve-note-matched =
    { $pattern } matched { $packages ->
        [one] 1 package
       *[other] { $packages } packages
    }
solve-note-matched-groups =
    { $pattern } matched { $groups ->
        [one] 1 group
       *[other] { $groups } groups
    } and { $packages ->
        [one] 1 package
       *[other] { $packages } packages
    }
solve-note-names = { $list }
solve-note-groups = Groups: { $list }
solve-note-packages = Packages: { $list }
solve-note-and-more = { $shown }, and { $rest } more
solve-note-ignoring-package = ignoring package { $package }
solve-note-ignoring-upgrade = { $name }: ignoring package upgrade ({ $old } => { $new })
solve-note-ignoring-downgrade = { $name }: ignoring package downgrade ({ $old } => { $new })
solve-note-ignoring-replacement = ignoring package replacement ({ $old } => { $new })
solve-note-blocked-replacement = cannot replace { $old } by { $new } from { $repository }: { $held } is already in the transaction
solve-note-questions-withheld =
    { $count ->
        [one] 1 further provider question not asked; the first candidate was taken
       *[other] { $count } further provider questions not asked; the first candidate was taken
    }
solve-note-dependency-cycle = { $name } is on a dependency cycle; it may be installed before something it depends on
solve-note-depends-unreadable = the dependencies of { $name } cannot be read; it may be installed before something it depends on
solve-note-problems-dropped =
    { $count ->
        [one] 1 further problem not shown
       *[other] { $count } further problems not shown
    }
solve-note-broken-dependency = { $name } requires { $relation }, which nothing installed provides
solve-note-broken-dropped =
    { $count ->
        [one] 1 further broken dependency not shown
       *[other] { $count } further broken dependencies not shown
    }
solve-note-divergences =
    { $count ->
        [one] 1 dependency requirement was satisfied by a candidate pacman would not have tried first; the plan is valid and may differ from `pacman -Sp`
       *[other] { $count } dependency requirements were satisfied by a candidate pacman would not have tried first; the plan is valid and may differ from `pacman -Sp`
    }
solve-note-divergence = { $name } requires { $relation }: took { $taken }, pacman would have tried { $preferred }
solve-note-divergences-dropped =
    { $count ->
        [one] 1 further requirement not shown
       *[other] { $count } further requirements not shown
    }
