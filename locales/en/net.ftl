# The errors of piko-net, the downloads and the database refresh.
#
# A $file is a file name, a $url a URL with no user information, and a $reason English text the
# library, a server or the download helper wrote.

# $list is one server per line.
net-error-all-servers-failed =
    could not download { $file } from any of { $count ->
        [one] 1 server
       *[other] { $count } servers
    }:
    {"  "}{ $list }
net-attempt = { $url }: { $reason }
net-error-no-servers = repository { $repo } has no Server configured
net-error-keyring-unusable = a repository's SigLevel requires a signature check, and the keyring cannot be used
net-error-duplicate-target = { $file } was listed more than once in a single batch
net-error-wrong-lock = the lock at { $lock } does not belong to the database that holds { $sync_dir }
net-error-too-large = { $file } exceeds the { $max } byte download limit
net-error-larger-than-declared = { $file } is larger than the { $declared } bytes its repository declares
net-error-smaller-than-declared = { $file } is { $received } bytes, and its repository declares { $declared }
net-error-empty-download = the download of { $file } was empty (nothing was written)
# $reason is a sig-rejection message.
net-error-signature-rejected = the downloaded { $file } was rejected: { $reason } (the existing database is unchanged)
# $reason is a net-uncheckable message or a sig-error message.
net-error-signature-uncheckable = cannot check the signature of the downloaded { $file }: { $reason }
# $reason is what a server, the HTTP client or the download helper said, in English.
net-error-request = failed to download { $url }: { $reason }
net-error-io-download = failed to download { $path }
net-error-io-create = failed to create { $path }
net-error-io-read-download = failed to read the download of { $path }
net-error-io-write-download = failed to write the download of { $path }
net-error-cancelled = the download was cancelled
net-error-sandbox = the download sandbox failed: { $reason }

# Why the signature of a downloaded database could not be checked. $reason is what the download
# helper reported, in English.
net-uncheckable-unreachable = could not fetch { $url }: { $reason }
net-uncheckable-status = { $url } answered HTTP { $status } rather than 200
net-uncheckable-empty = { $url } returned an empty signature
net-uncheckable-absent = { $url } does not exist, and the policy requires a signature
net-uncheckable-no-keyring = the policy requires a signature but no keyring was given

# Two lines of a list.
net-join-lines =
    { $head }
    {"  "}{ $tail }

# A freshness note. $reason is a net-error-signature-rejected or net-error-signature-uncheckable
# message.
net-note-probe-refused = Piko looked for a newer { $file } on { $server }, because the one it has is old, and did not install it: { $reason }. Piko keeps the { $file } it has, and asks no other server.

# A host that failed too many times. The run does not ask it again.
net-host-skipped = too many errors from { $host }, skipping it for the rest of this run

# A freshness note: what a refresh learned about how recent a database is. $file is the file
# name, such as core.db. $date is a date the program wrote. $candidate, $installed, $replaced and
# $publication are net-publication messages. $age, $ahead and $limit are net-age messages.
net-note-behind = The { $file } of { $server } is older than the one Piko already has (last modified { $date }). Piko tried the next server.
# $reason is English text the library, a server or the download helper wrote.
net-note-unavailable = Piko could not get the { $file } from { $server }: { $reason }. Piko tried the next server.
net-note-lost-signature = Piko refused the { $file } from { $server }. It has no valid signature, and the one Piko already has is signed ({ $installed }). A mirror can do this to hold back updates.
net-note-refused-older = Piko refused the signed { $file } from { $server } ({ $candidate }). It is older than the one Piko already has ({ $installed }). A mirror can do this to hold back updates.
net-note-older = The { $file } of { $server } ({ $candidate }) is older than the one Piko already has ({ $installed }). Piko tried the next server.
net-note-accepted-older = Piko installed an older { $file } from { $server } ({ $candidate }, the previous one { $replaced }), because older databases are accepted.
# $checked is net-no-other-server or net-other-servers.
net-note-stale = { $file } is { $age } old ({ $publication }). { $checked } A mirror may be out of date, or may hold back updates. The limit is { $limit }.
net-note-future-baseline = The { $file } that Piko already has is dated { $ahead } in the future ({ $publication }) and is not signed. Piko did not use that date to refuse an older { $file }. Check the system clock.
net-note-future = { $file } is dated { $ahead } in the future ({ $publication }). Check the system clock.
net-note-kept = No server has a { $file } as new as the one Piko already has ({ $installed }). Piko keeps that one.
net-publication-signed = signed { $date }
net-publication-published = published { $date }
net-publication-undated = undated
net-no-other-server = No other server was available to check it against.
net-other-servers =
    { $count ->
        [one] 1 other server has nothing newer.
       *[other] { $count } other servers have nothing newer.
    }
net-age-days =
    { $count ->
        [one] 1 day
       *[other] { $count } days
    }
net-age-hours =
    { $count ->
        [one] 1 hour
       *[other] { $count } hours
    }
net-age-minutes =
    { $count ->
        [one] 1 minute
       *[other] { $count } minutes
    }
