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
