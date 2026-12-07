# wlmouse-tray

Petit démon qui affiche le niveau de batterie d'une souris **WLMOUSE Beast Max**
dans la zone de notification (KDE Plasma 6 / Wayland, via StatusNotifierItem).
L'icône affiche directement le pourcentage, colorée selon le niveau,
entourée d'un cadre doré pendant la charge, avec un « zz » quand la souris est en veille.

**État : en développement.** L'icône de notification, le suivi de la
batterie de la vraie souris et les alertes de batterie faible fonctionnent ;
il n'y a pas encore de fichier de configuration.

## Crédits

La communication avec la souris repose sur la crate `wlmouse-core` du dépôt
[joaquimoiio/softwares](https://github.com/joaquimoiio/softwares) (licence MIT),
utilisée comme dépendance git épinglée sur un commit précis.

## Compilation

```sh
cargo build --release
```

Le binaire se trouve ensuite dans `target/release/wlmouse-tray`.

## Utilisation

```sh
cargo run --release
```

Sans option, le démon suit la vraie souris (câble préféré au récepteur ;
le changement est détecté en 2 secondes). Il écoute passivement les
notifications de la souris (batterie, veille, profil, DPI), sans gêner les
autres programmes, et ne l'interroge qu'au démarrage, au réveil, et après
5 minutes sans nouvelle de la batterie (toutes les 30 secondes si la souris
n'a pas d'interface de notifications), jamais plus d'une fois toutes les
5 secondes.

Avant chaque commande, il prend sans attendre un verrou exclusif
(`flock`) sur `$XDG_RUNTIME_DIR/wlmouse.lock` (à défaut
`/run/user/<uid>/wlmouse.lock`, sinon `/tmp/wlmouse-<uid>.lock`) et le
relâche aussitôt la commande finie ; si un autre programme le tient, la
lecture est reportée d'une seconde. Le fichier est créé en mode `0600` ;
un lien symbolique ou un fichier appartenant à un autre utilisateur est
refusé, et la commande part alors sans verrou. Le configurateur officiel ne prenant
pas ce verrou, aucune commande n'est non plus envoyée tant qu'un processus
`wlmouse-app` tourne.

L'ancienne option `--hidraw` est toujours acceptée et ne change rien.

Pour voir les notifications brutes et les lectures sur la sortie d'erreur :

```sh
WLMOUSE_TRAY_DEBUG=1 cargo run --release
```

### Alertes de batterie faible

Une notification de bureau prévient quand la batterie descend à 20 %
(« Pense à la brancher. »), puis une seconde, critique, à 10 %. Chacune ne
s'affiche qu'une fois ; elles se réarment quand le niveau repasse au-dessus
de 25 % ou que la souris se met en charge, pour éviter d'en recevoir une à
chaque petite variation autour du seuil. Aucune alerte pendant la charge ;
une souris en veille compte avec son dernier niveau connu. Si le démon
démarre déjà sous un seuil, l'alerte correspondante s'affiche une fois.
Les seuils sont fixes pour l'instant.

Les nœuds `/dev/hidraw*` de la souris doivent être lisibles et inscriptibles
par l'utilisateur (règle udev, par exemple via le groupe `users`).

## Démonstration

Pour voir l'icône, l'infobulle et le menu sans souris, le mode démo fait
défiler des états fictifs toutes les 2 secondes (78 %, 42 % en charge, 15 %,
5 %, 100 % en charge, 42 % en veille, souris non détectée, niveau inconnu) :

```sh
cargo run --release -- --demo
```

Sous 20 % hors charge, l'élément passe en statut « NeedsAttention ».
Menu → « Quitter » pour arrêter.

Le mode `--simulado` branche le vrai code de lecture de la batterie sur la souris
simulée de `wlmouse-core`, dont l'état change toutes les 2 secondes (82 %,
60 % en charge, 15 %, en veille, débranché, 100 % en charge) et qui le
notifie comme la vraie souris :

```sh
cargo run --release -- --simulado
```

## Licence

MIT
