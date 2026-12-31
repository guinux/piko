# Les écrans de la fenêtre principale, dans l'ordre de la barre latérale.
gui-screen-home = Accueil
gui-screen-updates = Mises à jour
gui-screen-search = Rechercher
gui-screen-installed = Installés
gui-screen-groups = Groupes
gui-screen-repositories = Dépôts
gui-screen-history = Historique
gui-screen-merge = Fichiers .pacnew
gui-screen-keys = Clés

# Le titre de la section de la barre latérale qui regroupe les écrans système.
gui-section-system = Système

# Le texte d'un écran qui n'a pas encore de contenu dans cette version.

# Les états par lesquels passe chaque écran.
gui-loading = Lecture du système…
gui-system-unreadable = Le système ne peut pas être lu

# Une ligne de paquet.
gui-badge-installed = Installé

# La sélection : les paquets que l'utilisateur marque, qu'une transaction installe ou supprime.
gui-selection-mark-install = Sélectionner { $name } pour l'installer
gui-selection-mark-remove = Sélectionner { $name } pour le supprimer
gui-selection-install-count = { $count ->
    [one] { $count } paquet à installer
   *[other] { $count } paquets à installer
}
gui-selection-remove-count = { $count ->
    [one] { $count } paquet à supprimer
   *[other] { $count } paquets à supprimer
}
gui-selection-install = Installer…
gui-selection-remove = Supprimer…
gui-selection-clear = Vider
gui-selection-unmark = Retirer { $name } de la sélection
gui-selection-holds-installs = La sélection contient des paquets à installer. Appliquez-la ou videz-la d'abord.
gui-selection-holds-removals = La sélection contient des paquets à supprimer. Appliquez-la ou videz-la d'abord.
gui-selection-replace = Remplacer la sélection
gui-selection-full = La sélection contient { $count } paquets. Une transaction ne peut pas en contenir plus.

# Le bouton qui vérifie les mises à jour, sans mot de passe. Il ne change pas le système.
gui-check = Vérifier les mises à jour
gui-check-runs = Vérification des mises à jour…
gui-check-incomplete = La vérification des mises à jour est incomplète. Des mises à jour peuvent manquer dans la liste.
gui-check-failed = La vérification des mises à jour n'a pas démarré{"\u00A0"}: { $reason }

# L'élément du menu principal qui rafraîchit les bases du système, avec un mot de passe.
gui-refresh = Rafraîchir les dépôts

# L'écran d'accueil : l'état du système, ce qui attend l'utilisateur, les dernières transactions
# et le nombre de paquets installés.
gui-home-see-updates = Voir les mises à jour
gui-home-attention = À traiter
gui-home-transaction = La dernière transaction ne s'est pas terminée
gui-home-problems = { $count ->
    [one] Un problème trouvé en lisant le système
   *[other] { $count } problèmes trouvés en lisant le système
}
gui-home-problems-more = { $count ->
    [one] et un autre
   *[other] et { $count } autres
}
gui-home-databases = Bases de dépôts à vérifier
gui-home-unreadable = { $count ->
    [one] Un dépôt ne peut pas être ouvert
   *[other] { $count } dépôts ne peuvent pas être ouverts
}
gui-home-pending = { $count ->
    [one] Un fichier de configuration à examiner
   *[other] { $count } fichiers de configuration à examiner
}
gui-home-pending-detail = Des paquets ont laissé des fichiers .pacnew ou .pacsave.
gui-home-orphans = { $count ->
    [one] Un paquet orphelin
   *[other] { $count } paquets orphelins
}
gui-home-orphans-detail = { $size } sur le disque
gui-home-orphans-unknown = Les paquets orphelins ne peuvent pas être trouvés
gui-home-recent = Activité récente
gui-home-history = Afficher l'historique
gui-home-installed = Paquets installés
gui-home-all = { $count ->
    [one] paquet
   *[other] paquets
}
gui-home-explicit = { $count ->
    [one] explicite
   *[other] explicites
}
gui-home-foreign = { $count ->
    [one] étranger
   *[other] étrangers
}

# L'écran des mises à jour.
gui-updates-count = { $count ->
    [one] { $count } mise à jour disponible
   *[other] { $count } mises à jour disponibles
}
gui-updates-summary-grow = { $download } à télécharger · +{ $change } sur le disque
gui-updates-summary-shrink = { $download } à télécharger · { $change } libérés sur le disque
gui-updates-all = Tout mettre à jour
gui-updates-group = { $count ->
    [one] { $count } paquet
   *[other] { $count } paquets
} · { $size }
gui-updates-more = { $count ->
    [one] Afficher { $count } autre mise à jour
   *[other] Afficher les { $count } autres mises à jour
}
gui-updates-none = Le système est à jour
gui-updates-none-found = Aucune mise à jour trouvée
gui-updates-unchecked = { $count ->
    [one] La base de { $names } ne peut pas être ouverte{"\u00A0"}: ses mises à jour sont inconnues.
   *[other] Les bases de { $names } ne peuvent pas être ouvertes{"\u00A0"}: leurs mises à jour sont inconnues.
}
gui-updates-held = { $count ->
    [one] { $count } mise à jour ignorée{"\u00A0"}: { $updates }
   *[other] { $count } mises à jour ignorées{"\u00A0"}: { $updates }
}
gui-updates-held-details = Détails
gui-held-title = { $count ->
    [one] Mise à jour ignorée
   *[other] Mises à jour ignorées
}
gui-held-package = { $name } { $from } → { $to }{"\u00A0"}: IgnorePkg = { $pattern }
gui-held-group = { $name } { $from } → { $to }{"\u00A0"}: IgnoreGroup = { $pattern }
gui-held-group-via = { $name } { $from } → { $to }{"\u00A0"}: IgnoreGroup = { $pattern }, par son groupe { $group }
gui-held-other = { $name } { $from } → { $to }{"\u00A0"}: { $reason }
gui-held-close = Fermer
gui-updates-failed = Les mises à jour ne peuvent pas être trouvées
gui-updates-dated-today = La base de dépôt la plus récente date d'aujourd'hui à { $time }.
gui-updates-dated-yesterday = La base de dépôt la plus récente date d'hier à { $time }.
gui-updates-dated = { $days ->
    [one] La base de dépôt la plus récente date du { $date }, il y a { $days } jour.
   *[other] La base de dépôt la plus récente date du { $date }, il y a { $days } jours.
}
gui-updates-stale = { $count ->
    [one] La base de { $names } a plus de { $days } jours. Vérifiez les mises à jour pour voir les plus récentes.
   *[other] Les bases de { $names } ont plus de { $days } jours. Vérifiez les mises à jour pour voir les plus récentes.
}
gui-updates-future = { $count ->
    [one] La base de { $names } est datée dans le futur. Vérifiez l'horloge du système.
   *[other] Les bases de { $names } sont datées dans le futur. Vérifiez l'horloge du système.
}
gui-updates-refreshed-today = Dernier rafraîchissement des dépôts : aujourd'hui à { $time }, par { $tool }.
gui-updates-refreshed-yesterday = Dernier rafraîchissement des dépôts : hier à { $time }, par { $tool }.
gui-updates-refreshed = { $days ->
    [one] Dernier rafraîchissement des dépôts : le { $date }, il y a { $days } jour, par { $tool }.
   *[other] Dernier rafraîchissement des dépôts : le { $date }, il y a { $days } jours, par { $tool }.
}
gui-updates-refresh-failed = { $count ->
    [one] Le dernier rafraîchissement n'a pas pu vérifier le dépôt { $names }. Des mises à jour de ce dépôt peuvent manquer dans la liste.
   *[other] Le dernier rafraîchissement n'a pas pu vérifier les dépôts { $names }. Des mises à jour de ces dépôts peuvent manquer dans la liste.
}

# Le menu qui trie une liste de paquets.
gui-sort = Trier
gui-sort-name = Nom
gui-sort-size = Taille
gui-sort-date = Date d'installation
gui-sort-installed = Installés d'abord
gui-sort-repository = Dépôt

# L'écran des paquets installés.
gui-installed-filter = Filtrer les paquets installés
gui-installed-mark-orphans = { $count ->
    [one] Supprimer l'orphelin
   *[other] Supprimer les { $count } orphelins
}
gui-installed-all = Tous
gui-installed-explicit = Explicites
gui-installed-none = Aucun paquet n'est installé

# L'écran de recherche.
gui-search-placeholder = Rechercher parmi les paquets
gui-search-start = Rechercher des paquets
gui-search-none = Aucun paquet ne correspond

# L'écran des dépôts.
gui-repositories-title = Dépôts
gui-repositories-summary = { $packages ->
    [one] { $packages } paquet
   *[other] { $packages } paquets
} · { $servers ->
    [one] { $servers } serveur
   *[other] { $servers } serveurs
}
gui-repositories-none = Aucun dépôt n'est configuré
gui-repositories-back = Revenir aux dépôts
gui-repositories-filter = Filtrer les paquets de ce dépôt
gui-repositories-packages = { $count ->
    [one] { $count } paquet
   *[other] { $count } paquets
}
gui-repositories-empty = Ce dépôt n'a aucun paquet

# L'écran des groupes.
gui-groups-title = Groupes de paquets
gui-groups-filter = Filtrer les groupes
gui-groups-no-match = Aucun groupe ne correspond
gui-groups-summary = { $packages ->
    [one] { $packages } paquet
   *[other] { $packages } paquets
}, { $installed ->
    [one] { $installed } installé
   *[other] { $installed } installés
} · { $repositories }
gui-groups-none = Aucun groupe
gui-groups-none-detail = Aucun paquet des dépôts n'appartient à un groupe.
gui-groups-back = Revenir aux groupes
gui-groups-members-filter = Filtrer les paquets de ce groupe
gui-groups-members = { $count ->
    [one] { $count } paquet
   *[other] { $count } paquets
}, { $installed ->
    [one] { $installed } installé
   *[other] { $installed } installés
}
gui-groups-members-held = { $count ->
    [one] { $count } paquet
   *[other] { $count } paquets
}, { $installed ->
    [one] { $installed } installé
   *[other] { $installed } installés
}, { $held ->
    [one] { $held } ignoré
   *[other] { $held } ignorés
}
gui-groups-install = Installer le groupe
gui-groups-install-detail = { $count ->
    [one] Sélectionner son paquet qui n'est pas installé
   *[other] Sélectionner ses { $count } paquets qui ne sont pas installés
}
gui-groups-install-none = Chaque paquet du groupe est installé, ou ignoré
gui-groups-remove = Supprimer le groupe
gui-groups-remove-detail = { $count ->
    [one] Sélectionner son paquet installé
   *[other] Sélectionner ses { $count } paquets installés
}
gui-groups-remove-none = Aucun paquet du groupe n'est installé

# Pourquoi une installation qui nomme un paquet n'installerait rien.
gui-held-back-package = Ignoré par IgnorePkg = { $pattern }
gui-held-back-group = Ignoré par IgnoreGroup = { $pattern }
gui-held-back-group-via = Ignoré par IgnoreGroup = { $pattern }, par son groupe { $group }
gui-held-back-other = Ignoré par { $reason }
gui-held-back-usage = La directive Usage des dépôts qui le contiennent ne permet pas de l'installer
gui-held-back-missing = Aucun dépôt ne le fournit

# L'écran de l'historique.
gui-history-filter-all = Tout
gui-history-filter-install = Installations
gui-history-filter-update = Mises à jour
gui-history-filter-removal = Suppressions
gui-history-filter-incident = Incidents
gui-history-none = Aucune transaction n'est enregistrée
gui-history-none-kept = Aucune transaction ne correspond à ces filtres
gui-history-search = Filtrer par nom de paquet
gui-history-failed = L'historique ne peut pas être lu
gui-history-older = Seules les { $count } dernières transactions s'affichent ici. `piko history --all` affiche aussi les plus anciennes.
gui-history-today = Aujourd'hui
gui-history-yesterday = Hier
gui-history-unknown-day = Date inconnue
gui-history-when = { $date } à { $time } · { $tool }
gui-history-when-unknown = Date inconnue · { $tool }
gui-history-tool-application = piko, depuis l'application
gui-history-tool-terminal = piko, dans un terminal
gui-history-title-install = { $others ->
    [0] Installer { $name }
    [one] Installer { $name } et 1 autre paquet
   *[other] Installer { $name } et { $others } autres paquets
}
gui-history-title-update = { $count ->
    [one] Mise à jour d'un paquet
   *[other] Mise à jour de { $count } paquets
}
gui-history-title-removal = { $others ->
    [0] Supprimer { $name }
    [one] Supprimer { $name } et 1 autre paquet
   *[other] Supprimer { $name } et { $others } autres paquets
}
gui-history-title-other = Aucun paquet modifié
gui-history-title-undo = Changements de paquets inversés
gui-history-installed = { $count ->
    [one] 1 installé
   *[other] { $count } installés
}
gui-history-upgraded = { $count ->
    [one] 1 mis à niveau
   *[other] { $count } mis à niveau
}
gui-history-downgraded = { $count ->
    [one] 1 rétrogradé
   *[other] { $count } rétrogradés
}
gui-history-removed = { $count ->
    [one] 1 supprimé
   *[other] { $count } supprimés
}
gui-history-no-change = Aucun changement
gui-history-failed-badge = Échec
gui-history-failed-title = La transaction a échoué
gui-history-cancelled = Annulée
gui-history-cancelled-title = Annulée à la demande
gui-history-cancelled-detail = La transaction s'est arrêtée entre deux étapes. Les changements ci-dessous ont eu lieu avant l'arrêt.
gui-history-interrupted = Interrompue
gui-history-interrupted-title = Interrompue avant sa fin
gui-history-interrupted-detail = Le processus s'est arrêté avant la fin de la transaction. Les changements ci-dessous ont eu lieu avant l'arrêt.
gui-history-changes = Changements
gui-history-command = Commande
gui-history-hooks = Hooks
gui-history-left = Fichiers .pacnew et .pacsave laissés
gui-history-undone = Inversée
# Le bouton qui inverse une transaction. Il nomme ce qui arrive aux paquets : personne ne doit le
# prendre pour une restauration du système. Le premier texte sert quand plusieurs
# choses changent.
gui-history-undo = Inverser ces changements de paquets…
gui-history-undo-resume = Reprendre l'opération interrompue…
gui-history-undo-upgrade = { $count ->
    [one] Remettre à niveau ce paquet…
   *[other] Remettre à niveau ces { $count } paquets…
}
gui-history-undo-downgrade = { $count ->
    [one] Rétrograder ce paquet…
   *[other] Rétrograder ces { $count } paquets…
}
gui-history-undo-remove = { $count ->
    [one] Supprimer ce paquet…
   *[other] Supprimer ces { $count } paquets…
}
gui-history-undo-reinstall = { $count ->
    [one] Réinstaller ce paquet…
   *[other] Réinstaller ces { $count } paquets…
}
gui-history-undo-note = Remet les versions précédentes des paquets.
gui-history-undo-refused = Cette transaction ne peut pas être inversée{"\u00A0"}: { $reason }.
gui-history-undo-later = Pour inverser cette transaction, inversez d'abord les plus récentes.
gui-change-installed = installé
gui-change-reinstalled = réinstallé
gui-change-upgraded = mis à niveau
gui-change-downgraded = rétrogradé
gui-change-removed = supprimé

# La fiche d'un paquet.
gui-details-update = Mise à jour
gui-details-in-repository = { $version } dans { $repository }
gui-details-reason = Raison de l'installation
gui-details-back = Retour
gui-details-back-to-list = Revenir à la liste
gui-details-close = Fermer les détails
gui-details-why = Pourquoi est-il installé{"\u00A0"}?
gui-why-required-by = Requis par
gui-why-optional-for = Optionnel pour
gui-why-only-required-by = Requis seulement par des paquets dont aucun paquet installé explicitement n'a besoin{"\u00A0"}:
gui-why-nothing = Rien ne le requiert
gui-reason-explicit = Installé explicitement
gui-reason-dependency = Installé comme dépendance
gui-details-licenses = Licences
gui-details-groups = Groupes
gui-details-show-group = Afficher le groupe { $group }
gui-details-depends = Dépend de
gui-details-optional = Dépendances optionnelles
gui-details-required-by = Requis par
gui-details-required-by-incomplete = Cette liste peut être incomplète
gui-details-provides = Fournit
gui-details-download-size = Taille du téléchargement
gui-details-installed-size = Taille installée
gui-details-packager = Empaqueteur
gui-details-build-date = Date de construction
gui-details-install-date = Date d'installation
gui-details-unreadable = La description de ce paquet ne peut pas être lue

# Les filtres de la recherche.
gui-search-filters = Afficher les filtres
gui-search-all-repositories = Tous les dépôts
gui-search-installed-only = Installés seulement
gui-search-count = { $count ->
    [one] { $count } résultat
   *[other] { $count } résultats
}

# La fiche d'un paquet : en-tête, onglets et sections.
gui-details-none = Sélectionnez un paquet
gui-details-gone = Ce paquet n'est plus dans la base de données où il se trouvait
gui-details-website = Site web
gui-details-install = Installer
gui-details-remove = Supprimer
gui-details-reinstall = Réinstaller
gui-details-selected = Sélectionné
gui-details-meta-available = { $version } · { $repository } · { $architecture } · non installé
gui-details-meta-other = { $version } · { $repository } · { $architecture } · { $installed } installé
gui-details-meta-installed = { $version } · { $repository } · { $architecture } · installé
gui-details-meta-local = { $version } · { $architecture } · installé, dans aucun dépôt
gui-details-overview = Aperçu
gui-details-dependencies = Dépendances
gui-details-files = Fichiers
gui-details-files-none = Ce paquet n'installe aucun fichier
gui-details-files-none-kept = Aucun fichier ne correspond à ce filtre
gui-details-files-filter = Filtrer les fichiers
gui-details-files-unreadable = Les fichiers ne peuvent pas être lus
gui-details-satisfied = Installé
gui-details-conflicts = Conflits
gui-details-conflicts-none = aucun

# Les sortes de paquets installés : le filtre, avec et sans son nombre, et les pastilles.
gui-installed-orphan = Orphelins
gui-installed-foreign = Étrangers
gui-installed-all-count = Tous { $count }
gui-installed-explicit-count = Explicites { $count }
gui-installed-orphan-count = Orphelins { $count }
gui-installed-foreign-count = Étrangers { $count }
gui-installed-orphans-unknown = Les orphelins ne peuvent pas être trouvés{"\u00A0"}: { $reason }
gui-badge-orphan = Orphelin
gui-badge-foreign = Étranger

# Le menu du panneau latéral.
gui-menu = Menu principal
gui-menu-install-files = Installer des fichiers de paquets…
gui-menu-about = À propos de piko
gui-preferences = Préférences
gui-preferences-updates = Mises à jour
gui-preferences-check = Vérifier automatiquement
gui-preferences-check-details = Après la connexion, puis chaque jour.
gui-preferences-check-missing = piko-updates, qui vérifie les mises à jour, n'est pas installé.
gui-preferences-check-unknown = systemd ne donne pas l'état de la vérification : { $reason }
gui-preferences-check-failed = La vérification automatique n'a pas été modifiée : { $reason }
gui-preferences-check-global = La vérification reste active : elle est activée pour tous les utilisateurs du système.
gui-about-comments = Installer, supprimer et mettre à jour les paquets du système
gui-about-license = piko est distribué sous la licence Apache 2.0 ou la licence MIT, au choix.
gui-shortcuts = Raccourcis clavier
gui-shortcuts-general = Général
gui-shortcuts-packages = Paquets
gui-shortcuts-screens = Écrans
gui-shortcut-search = Rechercher des paquets
gui-shortcut-install-files = Installer des fichiers de paquets
gui-shortcut-close = Fermer la fenêtre
gui-shortcut-quit = Quitter
gui-shortcut-mark = Marquer le paquet sélectionné
gui-shortcut-mark-range = Marquer tous les paquets depuis le dernier marqué (aussi Maj et un clic)
gui-shortcut-apply = Appliquer la sélection
gui-shortcut-back = Revenir en arrière dans les détails
gui-files-title = Installer des fichiers de paquets
gui-files-accept = Installer
gui-files-filter = Fichiers de paquets

# L'écran de transaction.
gui-transaction-title = Transaction
gui-transaction-authorizing = Le service demande votre autorisation.
gui-transaction-planning = Le service prépare la transaction.
gui-transaction-copying = Le service copie les fichiers de paquet : { $done } sur { $total }.
gui-transaction-cancel = Annuler
gui-transaction-background = Continuer en arrière-plan
gui-transaction-cancelling = Annulation de la transaction…
gui-commit-not-authorized = L'autorisation a été refusée. Rien n'a changé.
gui-transaction-unreadable = Le service a envoyé un message que cette version ne sait pas lire.
gui-call-failed = Le service n'a pas accepté la demande{" "}: { $reason }

# Le titre d'une demande.
gui-request-install-one = Installer { $name }
gui-request-install = { $count ->
    [one] Installer { $count } paquet
   *[other] Installer { $count } paquets
}
gui-request-install-files = { $count ->
    [one] Installer { $count } fichier de paquet
   *[other] Installer { $count } fichiers de paquets
}
gui-request-remove-one = Supprimer { $name }
gui-request-remove = { $count ->
    [one] Supprimer { $count } paquet
   *[other] Supprimer { $count } paquets
}
gui-request-upgrade = Mettre à jour le système
gui-request-undo = Inverser les derniers changements de paquets
gui-undo-subject = cette opération inverse la transaction du { $date } à { $time }

# Le plan à valider.
gui-plan-summary = { $install ->
    [0] Rien à installer
    [one] { $install } paquet à installer
   *[other] { $install } paquets à installer
}, { $upgrade ->
    [0] rien à mettre à niveau
    [one] { $upgrade } paquet à mettre à niveau
   *[other] { $upgrade } paquets à mettre à niveau
}, { $downgrade ->
    [0] {""}
    [one] { $downgrade } paquet à rétrograder, {""}
   *[other] { $downgrade } paquets à rétrograder, {""}
}{ $reinstall ->
    [0] {""}
    [one] { $reinstall } paquet à réinstaller, {""}
   *[other] { $reinstall } paquets à réinstaller, {""}
}{ $remove ->
    [0] rien à supprimer.
    [one] { $remove } paquet à supprimer.
   *[other] { $remove } paquets à supprimer.
}
gui-plan-tile-install = À installer
gui-plan-tile-upgrade = À mettre à niveau
gui-plan-tile-downgrade = À rétrograder
gui-plan-tile-reinstall = À réinstaller
gui-plan-tile-remove = À supprimer
gui-plan-tile-download = À télécharger
gui-plan-tile-disk = Sur le disque
gui-plan-disk-grows = +{ $size }
gui-plan-disk-shrinks = −{ $size }
gui-plan-disk-same = Inchangé
gui-plan-upgrade-review = Cette mise à jour diffère de la liste affichée. Vérifiez-la avant de l'appliquer.
gui-plan-undo-scope = Seuls les paquets changent. Vos réglages, vos données et ce que les scriptlets ont fait ne reviennent pas à un état antérieur.
gui-plan-notes = Remarques
gui-plan-warnings = Avertissements
gui-plan-held-title = { $count ->
    [one] Le plan supprime { $count } paquet que HoldPkg protège
   *[other] Le plan supprime { $count } paquets que HoldPkg protège
}
gui-plan-install = À installer
gui-plan-upgrade = À mettre à niveau
gui-plan-downgrade = À rétrograder
gui-plan-reinstall = À réinstaller
gui-plan-remove = À supprimer
gui-plan-group = { $count ->
    [one] { $count } paquet
   *[other] { $count } paquets
} · { $size }
gui-plan-count = { $count ->
    [one] { $count } paquet
   *[other] { $count } paquets
}
gui-plan-reason-required = requis par { $package }
gui-plan-reason-replaces = remplace { $package }
gui-plan-reason-replaced = remplacé par { $package }
gui-plan-reason-conflicts = en conflit avec { $package }
gui-plan-more = { $count ->
    [one] Afficher { $count } autre paquet
   *[other] Afficher les { $count } autres paquets
}
gui-plan-recursive = Supprimer aussi les dépendances devenues inutiles
gui-plan-reason-cascaded = dépend de { $package }, qui est supprimé
gui-plan-reason-unneeded = n'est plus nécessaire
gui-plan-reason-blocking = empêche la demande d'aboutir
gui-plan-install-apply = Appliquer
gui-plan-upgrade-apply = Mettre à jour
gui-plan-undo-apply = Inverser ces changements
gui-plan-undo-upgrade = Remettre à niveau
gui-plan-undo-downgrade = Rétrograder
gui-plan-undo-reinstall = Réinstaller
gui-plan-remove-apply = Supprimer
gui-held-confirm-title = { $count ->
    [one] Supprimer un paquet protégé{" "}?
   *[other] Supprimer { $count } paquets protégés{" "}?
}
gui-held-confirm-body = HoldPkg protège ces paquets{" "}: { $names }. Le système peut cesser de fonctionner sans eux.
gui-held-confirm-apply = Les supprimer

# La progression d'une transaction.
gui-progress-starting = Démarrage de la transaction
gui-progress-downloading = Téléchargement des paquets
gui-progress-verifying = Vérification des signatures et de l'intégrité
gui-progress-conflicts = Vérification des conflits de fichiers
gui-progress-disk-space = Vérification de l'espace disque
gui-progress-hooks = Exécution des hooks
gui-progress-installing = Installation de { $name }
gui-progress-upgrading = Mise à niveau de { $name }
gui-progress-downgrading = Rétrogradation de { $name }
gui-progress-reinstalling = Réinstallation de { $name }
gui-progress-removing = Suppression de { $name }
gui-progress-syncing = { $count ->
    [one] Écriture de { $count } paquet sur le disque
   *[other] Écriture de { $count } paquets sur le disque
}
gui-progress-download-detail = { $done } sur { $total } · { $percent }{" "}%
gui-progress-step-detail = { $done } sur { $total } · { $percent }{" "}%
gui-progress-steps = Étapes
gui-progress-log = Journal
gui-progress-no-cancel = L'écriture sur le disque a commencé{" "}: la transaction ne peut plus être annulée.
gui-log-hook = ({ $index }/{ $total }) { $hook }
gui-log-scriptlet = { $package }{" "}: { $kind }
gui-log-scriptlet-failed = { $package }{" "}: échec de { $kind }

# Les étapes d'une transaction.
gui-stage-resolve = Résolution des dépendances
gui-stage-resolve-detail = { $count ->
    [one] { $count } étape prévue
   *[other] { $count } étapes prévues
}
gui-stage-download = Téléchargement
gui-stage-verify = Signatures et intégrité
gui-stage-conflicts = Conflits de fichiers
gui-stage-disk-space = Espace disque
gui-stage-commit = Installation
gui-stage-hooks = Hooks
gui-stage-pending = En attente
gui-stage-running = En cours
gui-stage-passed = Aucun problème
gui-stage-skipped = Pas nécessaire
gui-stage-nothing-to-download = Rien à télécharger
gui-stage-download-detail = { $count ->
    [one] { $count } fichier
   *[other] { $count } fichiers
} · { $size }
gui-stage-count = { $done } sur { $total }
gui-stage-commit-detail = { $name } · { $done } sur { $total }
gui-stage-hooks-detail = { $count ->
    [one] { $count } hook
   *[other] { $count } hooks
}

# Un rafraîchissement des dépôts.
gui-refresh-title = Rafraîchissement des dépôts
gui-refresh-detail = piko télécharge la base de chaque dépôt et vérifie sa signature.
gui-refresh-note = Un dépôt dont la base ne peut pas être téléchargée ou vérifiée garde sa base actuelle.
gui-refresh-waiting = En attente
gui-refresh-downloading = Téléchargement
gui-refresh-downloading-size = Téléchargement · { $size }
gui-refresh-checking = Vérification
gui-refresh-updated = Mis à jour
gui-refresh-up-to-date = À jour
gui-refresh-kept = Base actuelle gardée{"\u00A0"}: celles des serveurs sont plus anciennes
gui-refresh-failed = Échec

# La fin d'une transaction.
gui-end-installed-one = { $name } est installé
gui-end-installed = { $count ->
    [one] { $count } paquet est installé
   *[other] { $count } paquets sont installés
}
gui-end-removed-one = { $name } est supprimé
gui-end-removed = { $count ->
    [one] { $count } paquet est supprimé
   *[other] { $count } paquets sont supprimés
}
gui-end-upgraded = Le système est à jour
gui-end-undone = { $count ->
    [one] La version précédente du paquet est réinstallée
   *[other] Les versions précédentes des paquets sont réinstallées
}
gui-end-undone-removed = { $count ->
    [one] Le paquet ajouté est supprimé
   *[other] Les paquets ajoutés sont supprimés
}
gui-end-refreshed = Les dépôts sont rafraîchis
gui-end-refreshed-detail = { $count ->
    [one] { $count } dépôt vérifié.
   *[other] { $count } dépôts vérifiés.
}
gui-end-summary = { $install ->
    [one] { $install } paquet installé
   *[other] { $install } paquets installés
}, { $upgrade ->
    [one] { $upgrade } mis à niveau
   *[other] { $upgrade } mis à niveau
}, { $downgrade ->
    [0] {""}
    [one] { $downgrade } rétrogradé, {""}
   *[other] { $downgrade } rétrogradés, {""}
}{ $reinstall ->
    [0] {""}
    [one] { $reinstall } réinstallé, {""}
   *[other] { $reinstall } réinstallés, {""}
}{ $remove ->
    [one] { $remove } supprimé
   *[other] { $remove } supprimés
}, { $hooks ->
    [one] { $hooks } hook exécuté.
   *[other] { $hooks } hooks exécutés.
}
gui-end-nothing = Rien à faire
gui-end-nothing-detail = Le système a déjà ce que vous avez demandé.
gui-end-expired = La transaction n'a pas été appliquée
gui-end-expired-detail = Le service piko n'a pas eu de réponse à temps, ou on lui a demandé de s'arrêter. Aucun paquet n'a changé.
gui-end-refused = La transaction est refusée
gui-end-refused-detail = Rien n'a changé sur le système.
gui-end-unchanged = La transaction s'est arrêtée
gui-end-unchanged-detail = Rien n'a changé sur le système.
gui-end-cancelled = La transaction est annulée
gui-end-cancelled-detail = La transaction s'est arrêtée entre deux étapes. L'historique montre les changements faits avant l'arrêt.
gui-end-part-way = La transaction s'est arrêtée en cours de route
gui-end-part-way-detail = Certains paquets ont changé, d'autres non. Lisez les messages ci-dessous avant de continuer.
gui-end-incomplete = Le rafraîchissement est incomplet
gui-end-incomplete-detail = Un dépôt n'a pas pu être rafraîchi. Aucun paquet n'a changé.
gui-end-other = La transaction s'est terminée{" "}: { $outcome }
gui-end-duration = Durée
gui-end-downloaded = Téléchargé
gui-end-disk = Espace disque
gui-end-databases = Dépôts
gui-end-errors = Erreurs
gui-end-facts = Détails
gui-end-remedies = Que faire{" "}?
gui-end-warnings = Avertissements
gui-end-notes = Remarques
gui-end-scriptlets = Scriptlets en échec
gui-end-optional = Dépendances optionnelles de { $name }
gui-end-done = Terminé
gui-end-history = Voir l'historique
gui-end-restart = Redémarrage conseillé
gui-end-restart-detail = Le système utilise l'ancienne version de { $packages } jusqu'au redémarrage.
gui-services-stale = { $count ->
    [one] Un service utilise encore l'ancienne version
   *[other] { $count } services utilisent encore l'ancienne version
}
gui-services-restart = Relancer
gui-services-restarting = Relance des services
gui-services-restarted = Les services relancés utilisent la nouvelle version
gui-services-failed = Des services n'ont pas redémarré
gui-services-not-restarted = Les services utilisent encore l'ancienne version
gui-end-pending = { $count ->
    [one] Un fichier de configuration à examiner
   *[other] { $count } fichiers de configuration à examiner
}
gui-end-pending-pacnew = Nouvelle version livrée par le paquet, à côté de votre fichier modifié
gui-end-pending-pacsave = Votre version modifiée, gardée quand le paquet a été supprimé
gui-end-pending-show = Examiner
gui-end-close = Fermer
gui-end-copy = Copier le rapport
gui-duration-seconds = { $seconds }{" "}s
gui-duration-minutes = { $minutes }{" "}min { $seconds }{" "}s

# Fermer la fenêtre pendant qu'une transaction se déroule seule, et la notification de sa fin.
gui-background-title = Une transaction est en cours
gui-background-body = Si vous fermez la fenêtre, la transaction continue en arrière-plan. Une notification vous prévient quand elle se termine.
gui-background-keep = Garder la fenêtre
gui-background-close = Fermer la fenêtre
gui-notification-see-history = L'historique de piko montre ce que la transaction a changé.

# Le service n'a pas pu être sollicité.
gui-failed-not-authorized = L'autorisation a été refusée
gui-failed-dismissed = L'authentification a été annulée
gui-failed-nothing-changed = Rien n'a changé sur le système.
gui-failed-unavailable = Le service piko n'est pas disponible
gui-failed-stopped = Le service piko s'est arrêté avant la fin de la transaction
gui-failed-stopped-detail = Si la transaction avait commencé à modifier le système, elle n'est pas terminée{"\u00A0"}: lancez `piko report` pour voir comment la terminer.
gui-failed-stopping = Le service piko est en train de s'arrêter
gui-failed-stopping-detail = Rien n'a changé sur le système. Réessayez dans un instant.
gui-failed-file = Le fichier de paquet { $path } ne peut pas être ouvert
gui-failed-other = Le service ne peut pas exécuter la transaction
gui-failed-retry = Réessayer

# Les dialogues d'une transaction.
gui-question-provider = Choisir un fournisseur
gui-question-provider-body = Plusieurs paquets fournissent { $relation }. Choisissez le paquet à installer.
gui-question-group = Installer le groupe { $group }
gui-question-group-body = Choisissez les paquets du groupe à installer.
gui-question-other = Le service pose une question{" "}: { $kind }
gui-question-cancel = Annuler
gui-question-choose = Choisir
gui-locked-title = Une autre transaction est en cours
gui-locked-busy = Le service piko exécute une autre transaction. Attendez qu'elle se termine, puis réessayez.
gui-locked-file = Un autre programme tient le verrou de la base des paquets ({ $path }). Attendez qu'il se termine, puis réessayez.
gui-locked-cancel = Annuler

# The keys screen.
gui-keys-unavailable = Les clés ne peuvent pas être listées
gui-keys-unreadable = Le trousseau { $path } ne peut pas être lu
gui-keys-none = Le trousseau ne contient aucune clé
gui-keys-none-detail = Lancez piko key init, puis piko key populate, en root.
gui-keys-ready = Trousseau prêt
gui-keys-ready-detail = Clé locale présente. { $vendors ->
    [one] Une clé maîtresse de confiance
   *[other] { $vendors } clés maîtresses de confiance
}, { $valid ->
    [one] une autre clé valide.
   *[other] { $valid } autres clés valides.
}
gui-keys-not-ready = Le trousseau n'a pas de clé locale
gui-keys-not-ready-detail = Aucune clé ne peut être de confiance sans elle. Lancez piko key init, puis piko key populate, en root.
gui-keys-count = { $count ->
    [one] Une clé
   *[other] { $count } clés
}
gui-keys-more = { $count ->
    [one] Afficher une autre clé
   *[other] Afficher les { $count } autres
}
gui-keys-group-added = Clés que vous avez ajoutées
gui-keys-group-added-detail = Signées par la clé locale, et nommées par aucun trousseau de distribution.
gui-keys-group-vendor = Clés maîtresses de { $keyring }
gui-keys-group-vendor-detail = Nommées par { $keyring }-trusted, et signées par la clé locale.
gui-keys-group-local = Clé locale du trousseau
gui-keys-group-local-detail = Créée à l'initialisation du trousseau. Elle signe les clés auxquelles le trousseau fait confiance.
gui-keys-group-other = Clés des paqueteurs et autres clés
gui-keys-group-other-detail = Une clé de paqueteur est valide quand les clés maîtresses la certifient.
gui-keys-origin-local = clé propre au trousseau
gui-keys-origin-vendor = clé maîtresse de { $keyring }
gui-keys-origin-added = ajoutée et signée localement
gui-keys-origin-other = valide par les certifications d'autres clés
gui-keys-revoked = Révoquée
gui-keys-expired = Expirée
gui-keys-disabled = Désactivée
gui-keys-signed-locally = Signée localement
gui-keys-full-trust = Confiance totale
gui-keys-valid = Valide
gui-keys-not-valid = Non valide
gui-keys-trust-ultimate = Ultime
gui-keys-trust-full = Totale
gui-keys-trust-marginal = Partielle
gui-keys-trust-never = Jamais
gui-keys-trust-undefined = Non définie
gui-keys-trust-unknown = Inconnue
gui-keys-fingerprint = Empreinte
gui-keys-validity = Validité
gui-keys-owner-trust = Confiance du propriétaire
gui-keys-algorithm = Algorithme
gui-keys-created = Créée le
gui-keys-expires = Expire
gui-keys-never = Jamais
gui-keys-state = État
gui-keys-identity = Autre identité

# The .pacnew screen.
gui-merge-unavailable = Les fichiers en attente ne peuvent pas être listés
gui-merge-none = Aucun fichier en attente
gui-merge-none-detail = Aucun paquet n'a laissé de fichier .pacnew ou .pacsave.
gui-merge-identical = { $count ->
    [one] Un fichier en attente est identique à votre version : le supprimer ne perd rien.
   *[other] { $count } fichiers en attente sont identiques à votre version : les supprimer ne perd rien.
}
gui-merge-remove-identical = Supprimer les identiques
gui-merge-failed = Le fichier n'a pas été modifié
gui-merge-unreadable = Cette paire ne peut pas être lue. La note sous la liste dit pourquoi.
gui-merge-tag-missing = Fichier installé absent
gui-merge-tag-unreadable = Illisible
gui-merge-detail-missing = Le fichier installé n'existe plus. Seul le fichier en attente reste.
gui-merge-detail-binary = Ces fichiers ne sont pas du texte. Gardez l'un ou l'autre en entier.
gui-merge-detail-identical = Les deux fichiers ont le même contenu. Supprimer le fichier en attente ne perd rien.
gui-merge-detail-pacnew = { $file } est la version de { $package } { $version }.
gui-merge-detail-pacsave = { $file } est votre ancienne version, sauvegardée par { $package } { $version }.
gui-merge-detail-protected = Ce fichier contient des données de ce système qu'aucun paquet ne possède, donc Piko ne le remplace jamais. Faites à la main les modifications que vous voulez, avec vipw ou vigr pour les comptes et les groupes.
gui-merge-too-many = { $count } différences sont trop nombreuses pour être affichées ici. Gardez un fichier en entier, ou fusionnez-les avec piko merge.
gui-merge-too-many-protected = { $count } différences sont trop nombreuses pour être affichées ici.
gui-merge-tally-conflicts = { $count ->
    [one] conflit à trancher
   *[other] conflits à trancher
}
gui-merge-tally-theirs = { $count ->
    [one] changement du paquet
   *[other] changements du paquet
}
gui-merge-tally-ours = { $count ->
    [one] changement à vous, gardé
   *[other] changements à vous, gardés
}
gui-merge-tally-differences = { $count ->
    [one] différence à trancher
   *[other] différences à trancher
}
gui-merge-side-base = version d'origine
gui-merge-side-ours = votre version
gui-merge-side-theirs = nouvelle version
gui-merge-side-installed = version installée
gui-merge-side-saved = version sauvegardée
gui-merge-conflict = Conflit
gui-merge-line = Ligne { $line }
gui-merge-choose-side = Ligne { $line }{"\u00A0"}: { $side }
gui-merge-from-package = Du paquet
gui-merge-from-you = À vous
gui-merge-from-both = Des deux
gui-merge-merged = Changements fusionnés automatiquement
gui-merge-no-line = (aucune ligne)
gui-merge-keep = Garder ma version
gui-merge-take = Prendre la nouvelle version
gui-merge-remove-pacsave = Supprimer la copie
gui-merge-restore-pacsave = Restaurer la copie
gui-merge-remove-pending = Supprimer le fichier en attente
gui-merge-tag-removable = Peut être supprimé
gui-merge-tag-review = À examiner
gui-merge-options = Que garder ?
gui-merge-recommended = Recommandé
gui-merge-option-merge = Fusionner
gui-merge-option-merge-changes = Garde { $ours ->
    [0] votre fichier
    [one] votre changement
   *[other] vos { $ours } changements
} et ajoute { $theirs ->
    [0] les lignes communes
    [one] le changement
   *[other] les { $theirs } changements
} du paquet.
gui-merge-option-conflicts = { $count ->
    [0] Aucun conflit à trancher.
    [one] Un conflit à trancher plus bas.
   *[other] { $count } conflits à trancher plus bas.
}
gui-merge-option-merge-differences = Aucune version d'origine dans le cache : pour chaque différence plus bas, choisissez la version à garder.
gui-merge-option-remove = Supprime { $file }.
gui-merge-option-take = Remplace votre fichier. Vos changements sont perdus.
gui-merge-option-restore = Remplace le fichier installé par cette copie. Les changements du fichier installé sont perdus.
gui-merge-conflicts-heading = Pour chaque conflit, choisissez la version à garder
gui-merge-preview = Voir le fichier obtenu
gui-merge-preview-pending = { $count ->
    [one] Tranchez le dernier conflit pour voir le fichier obtenu.
   *[other] Tranchez les { $count } conflits restants pour voir le fichier obtenu.
}
gui-merge-apply = Appliquer
gui-merge-bar-choose = Choisissez quoi garder
gui-merge-bar-no-conflict = Aucun conflit à trancher
gui-merge-bar-conflicts = { $decided ->
    [one] { $decided } conflit tranché sur { $total }
   *[other] { $decided } conflits tranchés sur { $total }
}
gui-merge-bar-differences = { $decided ->
    [one] { $decided } différence tranchée sur { $total }
   *[other] { $decided } différences tranchées sur { $total }
}

# The paths that refused a transaction.
gui-conflicts-title = Fichiers en conflit
gui-conflicts-count = { $count ->
    [one] Un fichier
   *[other] { $count } fichiers
}
gui-conflicts-more = { $count ->
    [one] Afficher un autre fichier
   *[other] Afficher les { $count } autres
}
gui-conflicts-target = aussi livré par { $package }
gui-conflicts-unowned = aucun propriétaire
gui-conflicts-owned = appartient à { $package }
gui-conflicts-unreachable = { $path } est un lien ou n'est pas un répertoire
gui-conflicts-overwrite = Écraser ces fichiers
gui-conflicts-overwrite-detail = { $count ->
    [one] Le paquet remplace le fichier listé ci-dessus, et aucun autre.
   *[other] Les paquets remplacent les { $count } fichiers listés ci-dessus, et aucun autre.
}
gui-conflicts-overwrite-button = Écraser et réessayer…
gui-conflicts-confirm = Écraser les fichiers sur le disque ?
gui-conflicts-confirm-detail = { $count ->
    [one] Le fichier listé est remplacé, et son contenu est perdu. Une authentification administrateur est demandée à chaque fois.
   *[other] Les { $count } fichiers listés sont remplacés, et leur contenu est perdu. Une authentification administrateur est demandée à chaque fois.
}
gui-cascade = Supprimer les paquets qui en dépendent
gui-cascade-detail = Le plan les liste avant toute suppression.
gui-cascade-button = Inclure ces paquets dans le plan
gui-broken-links = Continuer malgré tout
gui-broken-links-detail = Les paquets ci-dessus ne fonctionneront plus jusqu'à une mise à jour qui les accorde.
gui-broken-links-button = Continuer et réessayer
# Replaces txn-remedy-update, which names a command. $screen is gui-screen-updates.
gui-remedy-update = Le remède habituel est de mettre à jour tout le système, depuis l'écran «{" "}{ $screen }{" "}»
# Replaces txn-remedy-refresh, which names a command. $action is gui-refresh.
gui-remedy-refresh = Choisissez «{" "}{ $action }{" "}» dans le menu principal pour télécharger ce qui manque ou ce qui est endommagé
gui-merge-choose = Choisissez un fichier
gui-merge-choose-detail = Un paquet a livré une nouvelle version d'un fichier de configuration que vous avez modifié. Choisissez un fichier pour comparer les deux versions et décider quoi garder. Lire les deux fichiers demande une authentification administrateur.

# One problem a read of the system went past. $database is the name of a database, such as core
# or local. $problem is a db-diagnostic message.
gui-system-problem = { $database }{"\u00A0"}: { $problem }
