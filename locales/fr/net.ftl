# Les erreurs de piko-net, les téléchargements et le rafraîchissement des bases.
#
# Une espace insécable (U+00A0) précède le deux-points.

net-error-all-servers-failed =
    impossible de télécharger { $file } depuis { $count ->
        [one] le seul serveur
       *[other] aucun des { $count } serveurs
    }{" "}:
    {"  "}{ $list }
net-attempt = { $url }{" "}: { $reason }
net-error-no-servers = le dépôt { $repo } n'a aucun Server configuré
net-error-keyring-unusable = le SigLevel d'un dépôt demande une vérification de signature, et le trousseau est inutilisable
net-error-duplicate-target = { $file } figure plusieurs fois dans un même lot
net-error-wrong-lock = le verrou { $lock } n'appartient pas à la base qui contient { $sync_dir }
net-error-too-large = { $file } dépasse la limite de téléchargement de { $max } octets
net-error-larger-than-declared = { $file } dépasse les { $declared } octets que son dépôt déclare
net-error-smaller-than-declared = { $file } fait { $received } octets, et son dépôt en déclare { $declared }
net-error-empty-download = le téléchargement de { $file } était vide (rien n'a été écrit)
net-error-signature-rejected = { $file } téléchargé a été refusé{" "}: { $reason } (la base existante n'a pas changé)
net-error-signature-uncheckable = impossible de vérifier la signature de { $file } téléchargé{" "}: { $reason }
net-error-request = impossible de télécharger { $url }{" "}: { $reason }
net-error-io-download = impossible de télécharger { $path }
net-error-io-create = impossible de créer { $path }
net-error-io-read-download = impossible de lire le téléchargement de { $path }
net-error-io-write-download = impossible d'écrire le téléchargement de { $path }
net-error-cancelled = le téléchargement a été annulé
net-error-sandbox = le bac à sable de téléchargement a échoué{" "}: { $reason }

net-uncheckable-unreachable = impossible de récupérer { $url }{" "}: { $reason }
net-uncheckable-status = { $url } a répondu HTTP { $status } au lieu de 200
net-uncheckable-empty = { $url } a renvoyé une signature vide
net-uncheckable-absent = { $url } n'existe pas, et la politique exige une signature
net-uncheckable-no-keyring = la politique exige une signature, mais aucun trousseau n'a été fourni

net-join-lines =
    { $head }
    {"  "}{ $tail }

net-note-probe-refused = Piko a cherché un { $file } plus récent sur { $server }, car le sien est ancien, et ne l'a pas installé{" "}: { $reason }. Piko garde le { $file } qu'il a, et n'interroge aucun autre serveur.

# A host that failed too many times. The run does not ask it again.
net-host-skipped = trop d'erreurs de { $host }, il est ignoré jusqu'à la fin de cette exécution

# A freshness note: what a refresh learned about how recent a database is. $file is the file
# name, such as core.db. $date is a date the program wrote. $candidate, $installed, $replaced and
# $publication are net-publication messages. $age, $ahead and $limit are net-age messages.
net-note-behind = Le { $file } de { $server } est plus ancien que celui que Piko a déjà (modifié le { $date }). Piko a essayé le serveur suivant.
net-note-unavailable = Piko n'a pas pu obtenir le { $file } de { $server }{" "}: { $reason }. Piko a essayé le serveur suivant.
net-note-lost-signature = Piko a refusé le { $file } de { $server }. Il n'a pas de signature valide, et celui que Piko a déjà est signé ({ $installed }). Un miroir peut faire cela pour retenir des mises à jour.
net-note-refused-older = Piko a refusé le { $file } signé de { $server } ({ $candidate }). Il est plus ancien que celui que Piko a déjà ({ $installed }). Un miroir peut faire cela pour retenir des mises à jour.
net-note-older = Le { $file } de { $server } ({ $candidate }) est plus ancien que celui que Piko a déjà ({ $installed }). Piko a essayé le serveur suivant.
net-note-accepted-older = Piko a installé un { $file } plus ancien depuis { $server } ({ $candidate }, le précédent { $replaced }), car les bases plus anciennes sont acceptées.
# $checked is net-no-other-server or net-other-servers.
net-note-stale = { $file } date de { $age } ({ $publication }). { $checked } Un miroir peut ne pas être à jour, ou retenir des mises à jour. La limite est de { $limit }.
net-note-future-baseline = Le { $file } que Piko a déjà est daté de { $ahead } dans le futur ({ $publication }) et n'est pas signé. Piko n'a pas utilisé cette date pour refuser un { $file } plus ancien. Vérifiez l'horloge du système.
net-note-future = { $file } est daté de { $ahead } dans le futur ({ $publication }). Vérifiez l'horloge du système.
net-note-kept = Aucun serveur n'a de { $file } aussi récent que celui que Piko a déjà ({ $installed }). Piko garde celui-ci.
net-publication-signed = signé le { $date }
net-publication-published = publié le { $date }
net-publication-undated = non daté
net-no-other-server = Aucun autre serveur n'était disponible pour comparer.
net-other-servers =
    { $count ->
        [one] { $count } autre serveur n'a rien de plus récent.
       *[other] { $count } autres serveurs n'ont rien de plus récent.
    }
net-age-days =
    { $count ->
        [one] { $count } jour
       *[other] { $count } jours
    }
net-age-hours =
    { $count ->
        [one] { $count } heure
       *[other] { $count } heures
    }
net-age-minutes =
    { $count ->
        [one] { $count } minute
       *[other] { $count } minutes
    }
