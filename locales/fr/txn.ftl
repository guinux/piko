# Les erreurs de piko-txn, le moteur de transaction.
#
# Une espace insécable (U+00A0) précède le deux-points et le point-virgule.

## Une opération de fichier qui a échoué.

txn-error-io-stat = impossible d'examiner { $path }
txn-error-io-open = impossible d'ouvrir { $path }
txn-error-io-read = impossible de lire { $path }
txn-error-io-create-dir = impossible de créer le répertoire { $path }
txn-error-io-decompress = impossible de décompresser { $path }
txn-error-io-create = impossible de créer { $path }
txn-error-io-write = impossible d'écrire { $path }
txn-error-io-remove = impossible de supprimer { $path }
txn-error-io-rename = impossible de renommer vers { $path }
txn-error-io-sync = impossible d'écrire sur le disque { $path }
txn-error-io-chown = impossible de changer le propriétaire de { $path }

## Les erreurs.

txn-error-not-available = { $file_name } n'est disponible dans aucune source configurée (recherché dans { $searched })
txn-error-not-available-rejected = { $file_name } n'est disponible dans aucune source configurée (recherché dans { $searched }{" "}; écarté{" "}: { $rejected })
txn-error-unsupported-member-type = { $path }{" "}: { $member } est { $kind }{" "}; piko n'installe que des fichiers ordinaires, des répertoires et des liens
txn-error-hard-link-outside-package = { $path }{" "}: le lien physique { $member } désigne { $target }, qui n'est pas un membre précédent du paquet
txn-error-unusable-member-owner = { $member } appartient à { $uid }:{ $gid }, qui n'est pas un identifiant d'utilisateur et de groupe que piko peut attribuer
txn-error-unsafe-archive-path = { $path } n'est pas un chemin sûr à extraire{" "}: { $reason }
txn-error-path-escapes-root = { $path } serait extrait hors de la racine d'installation{" "}: { $component } — { $reason }
txn-error-package-limit-exceeded = { $path } dépasse la limite de { $limit } ({ $max })
txn-error-unsupported-compression = { $path } utilise { $format }{" "}; piko ne lit que les paquets gzip, zstd, xz et non compressés
txn-error-unsupported-package-compression = impossible d'installer { $packages }{" "}: piko ne lit que les paquets gzip, zstd, xz et non compressés
txn-error-extraction-refused = impossible d'extraire { $path }{" "}: { $reason }
txn-error-file-conflicts =
    la transaction écraserait { $count ->
        [one] { $count } fichier qui ne lui appartient pas
       *[other] { $count } fichiers qui ne lui appartiennent pas
    }{" "}:
    {"  "}{ $list }
txn-error-broken-links =
    la transaction casserait { $count ->
        [one] 1 paquet
       *[other] { $count } paquets
    }{"\u00A0"}:
    {"  "}{ $list }
txn-error-unreadable-entry = l'entrée installée { $entry } est illisible{" "}: { $reason }
txn-error-not-installed = non installé{" "}: { $names }
txn-error-hook-aborted = la transaction a été arrêtée par le hook { $hook }, qui définit AbortOnFail{" "}: il { $reason }{ $output }
txn-error-hooks-unusable = la transaction n'a pas commencé, car les hooks PreTransaction n'ont pas tous pu être lus{" "}:{ $problems }
txn-error-not-recorded = { $error }{" "}; les paquets précédents n'ont pas tous pu être enregistrés comme installés{" "}: { $record }
txn-error-pair-changed = { $path } a changé pendant la fusion, donc rien n'a été écrit
txn-error-merge-cut-short = { $path } est abîmé{" "}: { $reason }{" "}; le fichier fusionné est entier dans { $copy }
txn-error-journal-not-removed = { $error }{" "}; rien n'a été modifié, mais le journal est toujours là{" "}: { $journal }
txn-error-caused = { $error }{" "}: { $cause }
txn-error-cancelled =
    la transaction a été annulée après { $completed ->
        [one] { $completed } étape
       *[other] { $completed } étapes
    } sur { $total }
txn-error-signature-rejected = { $package }{" "}: { $reason }{ $discarded }
txn-error-signature-rejected-in-repository = { $package } (dépôt { $repository }){" "}: { $reason }{ $discarded }
txn-error-signature-uncheckable = impossible de vérifier la signature de { $package }{" "}: { $reason }
txn-error-checksum-mismatch = { $package }{" "}: son SHA-256 est { $found }, mais la base de données du dépôt publie { $published }{ $discarded }
txn-error-local-database-unreadable = impossible d'ouvrir la base locale { $path }
txn-error-disk-space =
    espace disque insuffisant pour la transaction{" "}:
    {"  "}{ $list }
txn-error-mount-table-unreadable = la table des montages { $path } est inutilisable{" "}: { $reason }
txn-error-no-writable-cache-dir = aucun répertoire de cache configuré n'est accessible en écriture ({ $rejected })
txn-error-plan-stale = { $name } a changé depuis le plan{" "}: le plan prévoit { $planned }, et { $installed } est installé{" "}; refaites le plan
txn-error-plan-stale-nothing-installed = { $name } a changé depuis le plan{" "}: le plan prévoit { $planned }, et rien n'est installé{" "}; refaites le plan
txn-stale-not-installed = qu'il ne soit pas installé
txn-error-unusable-source = { $path } n'est pas une source de paquets utilisable{" "}: { $reason }
txn-error-protected-file = { $path } contient des données de ce système qu'aucun paquet ne possède, donc piko ne le remplace jamais
txn-error-plan-inconsistent = le plan nomme un paquet que l'univers ne connaît pas (id { $id }) — c'est un bogue
txn-error-not-a-removal = le plan de suppression contient une étape qui n'est pas une suppression
txn-error-no-repository-candidate = { $name } n'a aucun candidat de dépôt à installer — c'est un bogue
txn-error-repository-package-unreadable = impossible de lire { $name } depuis son dépôt
txn-error-wrong-architecture = ces paquets ne sont pas construits pour l'architecture { $configured }{" "}: { $packages }
txn-error-duplicate-target = { $package } est nommé deux fois{" "}: { $first } et { $second }
txn-error-invalid-package-url = impossible de télécharger { $url }{" "}: { $reason }
txn-error-url-not-loaded = impossible de lire { $url } sans le télécharger
txn-error-keyring-unusable = impossible d'ouvrir le trousseau GnuPG { $path }
txn-error-journal-unreadable = { $path } enregistre une transaction illisible{" "}: { $reason }
txn-error-unconfigured-source = { $package } n'a aucune source configurée{" "}: { $reason }
txn-error-unfinished-transaction = { $path } enregistre une transaction inachevée
txn-error-empty-owner-target = une recherche de propriétaire demande un chemin, et a reçu une chaîne vide
txn-error-quoted = { $text }

## Les parties d'un message.

txn-join-comma = { $head }, { $tail }
txn-join-semicolon = { $head }{" "}; { $tail }
txn-join-or = { $head } ou { $tail }
txn-join-lines =
    { $head }
    {"  "}{ $tail }
txn-more = ... et { $count } de plus

txn-skipped = { $path } ({ $reason })
txn-skip-not-a-regular-file = pas un fichier ordinaire
txn-skip-unreadable = illisible
txn-skip-symbolic-link = un lien symbolique
txn-untrusted = non fiable{" "}: { $path }, { $distrust }

txn-rejected-cache-dir = répertoire de cache { $path } ignoré ({ $reason })
txn-rejection-not-a-directory = pas un répertoire
txn-rejection-not-writable = pas accessible en écriture
txn-rejection-no-write-bits = aucun droit d'écriture
txn-rejection-create-failed = création impossible{" "}: { $kind }
txn-rejection-untestable = son chemin n'a pas pu être vérifié

txn-unsafe-absolute = le chemin est absolu
txn-unsafe-parent-traversal = le chemin contient un composant '..'
txn-unsafe-current-directory = le chemin contient un composant '.' ou un séparateur répété
txn-unsafe-empty = le chemin est vide
txn-unsafe-blank = le chemin n'est fait que d'espaces
txn-unsafe-invalid-component = un composant n'est pas un nom de fichier utilisable
txn-unsafe-not-utf8 = le chemin n'est pas du texte UTF-8

txn-refuse-directory-in-the-way = un répertoire est sur le chemin

txn-file-conflict = { $package }{" "}: { $path } ({ $blocker })
txn-blocker-target = aussi dans { $other }
txn-blocker-owned = appartient à { $owner }
txn-blocker-exists = existe dans le système de fichiers
txn-blocker-unreachable = inaccessible{" "}: { $component } { $reason }

txn-partition-space = { $mount_point } demande { $needed }{" "}Mio, { $free }{" "}Mio libres
txn-read-only = { $path } est monté en lecture seule

txn-journal-not-text = ce n'est pas du texte
txn-journal-no-header = il n'a pas d'en-tête `piko-journal`
txn-journal-unknown-version = il utilise la version de format { $version }, et cette version de piko ne lit que la { $supported }
txn-journal-not-a-regular-file = ce n'est pas un fichier ordinaire
txn-journal-too-large = il est plus grand qu'un journal ne peut l'être

txn-member-character-device = un périphérique caractère
txn-member-block-device = un périphérique bloc
txn-member-fifo = un tube nommé (FIFO)
txn-member-contiguous-file = un fichier contigu
txn-member-gnu-sparse-file = un fichier creux GNU
txn-member-pax-global-header = un en-tête global pax
txn-member-unknown = un membre de type inconnu

txn-obstacle-symlink = c'est un lien symbolique
txn-obstacle-not-a-directory = ce n'est pas un répertoire
txn-obstacle-unexaminable = il n'a pas pu être examiné

txn-limit-compressed-size = taille compressée
txn-limit-inflated-size = taille décompressée
txn-limit-declared-size = taille installée que le plan déclare
txn-limit-member-count = nombre de membres
txn-limit-xattr-count = nombre d'attributs étendus
txn-limit-xattr-size = taille des attributs étendus
txn-limit-scriptlet-size = taille du scriptlet
txn-limit-pkginfo-size = taille du .PKGINFO
txn-limit-merge-base-size = taille de la base de fusion
txn-limit-backup-file-size = taille du fichier sauvegardé
txn-limit-signature-size = taille de la signature

txn-refusal-not-base64 = la signature que publie la base de données du dépôt n'est pas en base64{" "}: { $reason }

txn-discarded-no = {""}
txn-discarded-removed = {" "}; il a été retiré du cache, et la prochaine exécution le téléchargera à nouveau
txn-discarded-failed = {" "}; il n'a pas pu être retiré du cache{" "}: { $reason }

txn-name-format = { $name } ({ $format })

# Pourquoi un fichier .pacnew ou .pacsave en attente n'a pas été examiné.
txn-merge-unreadable-entry = la liste des fichiers de sauvegarde de { $package } ne peut pas être lue{"\u00A0"}: { $reason }
txn-merge-uncomparable = { $path } ne peut pas être comparé{"\u00A0"}: { $reason }
txn-merge-outside-root = { $path } ne peut pas être résolu dans la racine{"\u00A0"}: { $reason }
txn-merge-unlistable = { $path } ne peut pas être listé{"\u00A0"}: { $reason }
txn-merge-unusable-number = { $path } ne porte pas de numéro de .pacsave utilisable

# Ce dont une transaction terminée avertit.
txn-scriptlet-truncated = la sortie du scriptlet de { $package } a été tronquée
txn-hook-truncated = la sortie du hook { $hook } a été tronquée
txn-hook-failed = hook { $hook }{"\u00A0"}: { $reason }

# What the disk-space estimate could not measure. The transaction is still checked, on what
# was measured. $reason is the error of the system, in English.
txn-space-mount-point-unknown = impossible de déterminer le point de montage de { $path }
txn-space-mount-unreadable = impossible de lire les informations du système de fichiers de { $path }{"\u00A0"}: { $reason }
txn-space-file-unreadable = impossible de lire les informations du fichier { $path }
txn-space-not-listed = { $count ->
        [one] { $count } autre problème n'est pas affiché
       *[other] { $count } autres problèmes ne sont pas affichés
    }

# What a .PKGINFO holds that the install reads past. $package is the name of the package.
# $key is a key of the file, quoted. $reason is English text.
txn-package-problem = { $package }{"\u00A0"}: { $problem }
txn-pkginfo-invalid-field = { $error }{"\u00A0"}; elle est enregistrée telle qu'elle est écrite
txn-pkginfo-missing-key = la clé { $key } manque
txn-pkginfo-unknown-key = clé inconnue { $key } à la ligne { $line }
txn-pkginfo-unknown-keys-dropped =
    { $count ->
        [one] { $count } autre ligne de clé inconnue
       *[other] { $count } autres lignes de clé inconnue
    }
txn-pkginfo-malformed = la ligne { $line } n'est pas de la forme `clé = valeur`
txn-pkginfo-missing = { $key } manque
txn-pkginfo-duplicate = { $key } apparaît deux fois
txn-pkginfo-invalid = { $key }{"\u00A0"}: { $value } n'est pas valide{"\u00A0"}: { $reason }

# A record that could not be written. The transaction is not changed. $reason is English text.
txn-record-log = impossible d'écrire le journal des transactions dans { $path }{"\u00A0"}: { $reason }
txn-record-store = impossible d'écrire l'historique des transactions dans { $path }{"\u00A0"}: { $reason }
txn-record-sync = impossible d'écrire l'enregistrement des bases rafraîchies dans { $path }{"\u00A0"}: { $reason }

# The log or the history could not be read. $reason is English text.
txn-record-unreadable = impossible de lire l'historique des transactions dans { $path }{"\u00A0"}: { $reason }

# The stash keeps a copy of each file a transaction destroys that no package holds. $reason is one
# of the four messages that follow, or what the system answered.
txn-stash-not-kept = aucune copie de { $path } n'est gardée{"\u00A0"}: { $reason }
txn-stash-too-large = les copies prendraient plus de { $max } Mio
txn-stash-no-space = il n'y a pas assez d'espace libre
txn-stash-special-file = ce n'est ni un fichier ordinaire ni un lien symbolique
txn-stash-not-written = aucune copie n'est gardée des fichiers que cette transaction écrase ou supprime{"\u00A0"}: { $reason }
# After a transaction that copied files. $paths lists the first ones, and $more counts the others.
txn-stashed =
    { $count ->
        [one] piko a gardé une copie d'un fichier que la transaction a écrasé ou supprimé, pour que `piko undo` puisse le restaurer
       *[other] piko a gardé une copie de { $count } fichiers que la transaction a écrasés ou supprimés, pour que `piko undo` puisse les restaurer
    }{"\u00A0"}: { $paths }{ $more ->
        [0] {""}
       *[other] {" "}et { $more } de plus
    }
# An undo could not bring a file back. $archive is a tar archive.
txn-stash-occupied = { $path } n'a pas été restauré, car un autre fichier est à sa place{"\u00A0"}; sa copie est dans { $archive }
txn-stash-not-restored = { $path } n'a pas été restauré{"\u00A0"}: { $reason }{"\u00A0"}; sa copie est dans { $archive }
txn-stash-unreadable = impossible de lire les fichiers gardés dans { $archive }{"\u00A0"}: { $reason }

# The packages that a transaction leaves without a library they need. $libraries lists the names of
# the first libraries, such as libfoo.so.4, and $more counts the others.
txn-links-removed =
    { $package } a besoin de { $libraries }{ $more ->
        [0] {""}
       *[other] {" "}et { $more } de plus
    }, que cette transaction supprime
txn-links-removed-foreign =
    { $package } a besoin de { $libraries }{ $more ->
        [0] {""}
       *[other] {" "}et { $more } de plus
    }, que cette transaction supprime{"\u00A0"}; ce paquet n'est dans aucun dépôt, recompilez-le après la transaction
# $needed and $installed are two versions of one library, such as libfoo.so.5 and libfoo.so.4.
txn-links-other-version = { $package } a besoin de { $needed }, mais ce système a { $installed }
txn-links-not-checked = les bibliothèques dont { $path } de { $package } a besoin ne sont pas vérifiées

# The modules of the running kernel, which piko leaves on disk after an update of that kernel.
# $release is a version of the kernel, and $reason what the system answered.
txn-modules-kept = les modules du noyau en cours { $release } restent sur le disque jusqu'au redémarrage
txn-modules-not-kept = les modules du noyau en cours { $release } ne sont pas gardés{"\u00A0"}: { $reason }
txn-modules-not-deleted = les modules gardés du noyau { $release } ne sont pas supprimés{"\u00A0"}: { $reason }

# The programs that still run a file the transaction replaced. $outcome says how `systemctl` ended.
txn-stale-programs = des programmes de votre session ou du système utilisent encore l'ancienne version de fichiers que la transaction a remplacés{"\u00A0"}; fermez la session ou redémarrez le système pour y mettre fin
txn-services-not-restarted = au moins un service n'a pas été relancé{"\u00A0"}: systemctl { $outcome }

# Why no transaction can be undone. $packages and $architectures are lists separated by commas.
txn-undo-nothing = il n'y a aucune transaction à annuler
txn-undo-other-tool = la dernière transaction n'a pas été exécutée par piko ({ $tool }), et piko n'annule que les siennes
txn-undo-not-recorded = la dernière transaction n'est pas décrite dans l'historique de cette base
txn-undo-changed = { $name } a changé après la transaction, et l'historique ne dit pas comment
txn-undo-not-cached = le cache des paquets ne contient pas { $packages }
txn-undo-several-architectures = le cache des paquets contient { $package } pour plusieurs architectures{"\u00A0"}: { $architectures }
txn-undo-remedy-not-cached = une annulation ne télécharge rien{"\u00A0"}; placez ces paquets dans un répertoire de cache pour annuler la transaction

# Before an undo is confirmed. $paths lists the first files, and $more counts the others.
txn-undo-subject = ceci annule la transaction du { $when }
# The history has no install reason for these packages. $packages is a list separated by commas.
txn-undo-assumed-explicit = l'historique ne dit pas pourquoi { $packages } était installé{"\u00A0"}; il revient comme installé explicitement
txn-undo-restored =
    ces fichiers reviennent des copies que piko a gardées{"\u00A0"}: { $paths }{ $more ->
        [0] {""}
       *[other] {" "}et { $more } de plus
    }
txn-undo-lost =
    la transaction a détruit ces fichiers, et piko n'en a aucune copie{"\u00A0"}; ils ne reviennent pas{"\u00A0"}: { $paths }{ $more ->
        [0] {""}
       *[other] {" "}et { $more } de plus
    }
txn-undo-lost-unnamed = la transaction pouvait écraser ou supprimer des fichiers sans copie{"\u00A0"}; ils ne reviennent pas
txn-undo-left =
    la transaction a laissé ces fichiers, et l'annulation n'y touche pas{"\u00A0"}: { $paths }{ $more ->
        [0] {""}
       *[other] {" "}et { $more } de plus
    }
txn-undo-limits = ce que les scriptlets ont fait et les données converties par une version plus récente ne reviennent pas
txn-undo-partial-upgrade = la prochaine mise à jour du système réinstalle les versions plus récentes{"\u00A0"}; d'ici là, un paquet que vous installez peut en avoir besoin

# The cache directory a download goes into did not exist, and was created.
txn-creating-cache = le cache { $path } n'existe pas, création...

# What to do after a transaction that would leave a package without a library.
txn-remedy-update = Le remède habituel est `piko update`, qui met à jour tous les paquets ensemble

# A configured repository has no database that can be opened. $reason is another message.
txn-repositories-unopened = une transaction a besoin de la base de chaque dépôt configuré
txn-repository-unopened = la base du dépôt { $name } est inutilisable{"\u00A0"}: { $reason }
txn-remedy-refresh = Lancez `piko refresh` pour télécharger ce qui manque ou ce qui est endommagé

# A previous transaction left its journal, and refuses every transaction.
txn-remedy-unfinished = Une transaction précédente ne s'est pas terminée{"\u00A0"}; lancez `piko report` pour la voir
