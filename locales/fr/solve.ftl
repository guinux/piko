# Le planificateur de transactions : pourquoi une demande n'a pas de solution.
#
# Chaque valeur est déjà échappée par l'interface : un nom de paquet avec sa version, le nom d'un
# dépôt, ou une entrée %DEPENDS% telle quelle. Un paquet dans une phrase est l'un des messages
# `solve-candidate-`, sauf si la phrase dit son origine.

## Candidate : comment un paquet s'affiche dans les messages ci-dessous, avec son origine.

solve-candidate-installed = { $package } (installé)
solve-candidate-repository = { $package } ({ $repository })
solve-candidate-file = { $package } (fichier)
solve-candidate-unknown = <inconnu>

## Fact : une clause du noyau insatisfiable.

solve-fact-requested = { $package } a été demandé
solve-fact-excluded = { $package } ne peut pas être sélectionné
solve-fact-must-remain = { $package } est installé et doit rester
solve-fact-requires = { $package } dépend de { $relation }
solve-fact-conflicts = { $package } est en conflit avec { $other }
solve-fact-replaces = { $package } remplace { $replaced }
solve-fact-ignored = { $candidate } satisferait { $relation }, mais il est ignoré ({ $reason })
solve-fact-no-version = rien ne satisfait { $relation }, le candidat le plus proche est { $nearest }
solve-fact-chose = { $chosen } a été choisi pour satisfaire { $relation }, dont { $package } dépend
solve-fact-same-name = { $first } et { $second } sont deux versions du même paquet

## Shape : la nature de l'échec. L'interface l'affiche après « Erreur : ».

solve-shape-unsatisfied = rien ne satisfait { $relation }
solve-shape-ignored-only = tous les candidats qui satisfont { $relation } sont ignorés
solve-shape-chosen-provider = { $chosen } a été choisi pour satisfaire { $relation }, et ne laisse aucune solution
solve-shape-conflict = { $first } et { $second } ne peuvent pas être installés ensemble
solve-shape-removal = supprimer { $package } laisserait des dépendances non satisfaites
solve-shape-unclassified = la transaction demandée n'a pas de solution

## Remedy : un changement qui rend la demande soluble. L'interface l'affiche après « Essayez : ».

solve-remedy-drop-target = retirer { $package } de la transaction
solve-remedy-allow-removal = accepter la suppression de { $package }
solve-remedy-choose-other = prendre { $provider } pour { $relation } à la place
solve-remedy-unignore = autoriser { $package }, que { $reason } exclut

## Échecs de cible et de motif : pourquoi une cible nommée ne désigne rien.

solve-target-invalid = { $target } n'est pas une chaîne de dépendance valide
solve-target-not-found = aucun paquet satisfaisant { $target } n'a été trouvé dans les dépôts configurés
solve-target-not-found-nearest = aucun paquet satisfaisant { $target } n'a été trouvé dans les dépôts configurés ; le candidat le plus proche est { $nearest }
solve-target-ignored = tous les paquets satisfaisant { $target } sont ignorés
solve-pattern-not-found = aucun paquet ni groupe correspondant à { $pattern } n'a été trouvé dans les dépôts configurés
solve-pattern-not-installed = aucun paquet ni groupe installé ne correspond à { $pattern }
solve-pattern-too-broad = { $pattern } correspond à plus de { $limit } paquets
solve-pattern-ignored = tous les paquets correspondant à { $pattern } sont ignorés
solve-pattern-versioned = { $target } est un motif glob avec une contrainte de version
solve-not-installed = aucun paquet ni groupe installé ne s'appelle { $name }
solve-package-not-installed = le paquet { $name } n'est pas installé
solve-breaks-dependencies = la transaction casserait des dépendances de paquets installés
solve-install-breaks = installer { $satisfier } { $version } casse { $relation }, dont { $package } a besoin
solve-removal-breaks = supprimer { $satisfier } casse { $relation }, dont { $package } a besoin
solve-breaks-more = { $count ->
        [one] 1 autre dépendance cassée n'est pas affichée
       *[other] { $count } autres dépendances cassées ne sont pas affichées
    }
solve-lost-file-candidate = l'univers a perdu un fichier de paquet candidat

## Remarques sur un plan : ce qu'il a décidé et que ses étapes ne montrent pas.

# $details est une des lignes ci-dessous, ou plusieurs jointes par solve-note-join.
solve-note-detailed = { $note } ({ $details })
solve-note-join = { $head }{"\u00A0"}; { $tail }
# $reason nomme la liste et le motif, tels que pacman.conf les écrit.
solve-note-ignored-by = { $reason }
# $pattern est le motif tel que l'utilisateur l'a tapé.
solve-note-matched =
    { $pattern } correspond à { $packages ->
        [one] { $packages } paquet
       *[other] { $packages } paquets
    }
solve-note-matched-groups =
    { $pattern } correspond à { $groups ->
        [one] { $groups } groupe
       *[other] { $groups } groupes
    } et { $packages ->
        [one] { $packages } paquet
       *[other] { $packages } paquets
    }
solve-note-names = { $list }
solve-note-groups = Groupes{"\u00A0"}: { $list }
solve-note-packages = Paquets{"\u00A0"}: { $list }
solve-note-and-more = { $shown }, et { $rest } de plus
solve-note-ignoring-package = paquet { $package } ignoré
solve-note-ignoring-upgrade = { $name }{"\u00A0"}: mise à jour ignorée ({ $old } => { $new })
solve-note-ignoring-downgrade = { $name }{"\u00A0"}: rétrogradation ignorée ({ $old } => { $new })
solve-note-ignoring-replacement = remplacement de paquet ignoré ({ $old } => { $new })
solve-note-blocked-replacement = impossible de remplacer { $old } par { $new } du dépôt { $repository }{"\u00A0"}: { $held } est déjà dans la transaction
solve-note-questions-withheld =
    { $count ->
        [one] { $count } autre question sur un fournisseur n'a pas été posée{"\u00A0"}; le premier candidat a été pris
       *[other] { $count } autres questions sur un fournisseur n'ont pas été posées{"\u00A0"}; le premier candidat a été pris
    }
solve-note-dependency-cycle = { $name } fait partie d'un cycle de dépendances{"\u00A0"}; il peut être installé avant une de ses dépendances
solve-note-depends-unreadable = les dépendances de { $name } ne peuvent pas être lues{"\u00A0"}; il peut être installé avant une de ses dépendances
solve-note-problems-dropped =
    { $count ->
        [one] { $count } autre problème non affiché
       *[other] { $count } autres problèmes non affichés
    }
solve-note-broken-dependency = { $name } dépend de { $relation }, que rien d'installé ne fournit
solve-note-broken-dropped =
    { $count ->
        [one] { $count } autre dépendance cassée non affichée
       *[other] { $count } autres dépendances cassées non affichées
    }
solve-note-divergences =
    { $count ->
        [one] { $count } dépendance a été satisfaite par un candidat que pacman n'aurait pas essayé en premier{"\u00A0"}; le plan est valide et peut différer de `pacman -Sp`
       *[other] { $count } dépendances ont été satisfaites par un candidat que pacman n'aurait pas essayé en premier{"\u00A0"}; le plan est valide et peut différer de `pacman -Sp`
    }
solve-note-divergence = { $name } dépend de { $relation }{"\u00A0"}: { $taken } a été pris, pacman aurait essayé { $preferred }
solve-note-divergences-dropped =
    { $count ->
        [one] { $count } autre dépendance non affichée
       *[other] { $count } autres dépendances non affichées
    }
