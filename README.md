# wlmouse-tray

Petit démon qui affiche le niveau de batterie d'une souris **WLMOUSE Beast Max**
dans la zone de notification (KDE Plasma 6 / Wayland, via StatusNotifierItem).
L'icône affiche directement le pourcentage, colorée selon le niveau,
entourée d'un cadre doré pendant la charge, avec un « zz » quand la souris est en veille.

**État : en développement.** L'icône de notification et la lecture
périodique de la batterie fonctionnent. Sans option, l'icône affiche encore un
niveau inconnu : la lecture de la vraie souris n'est activée qu'avec
`--hidraw` (expérimental, voir plus bas).

## Crédits

La communication avec la souris repose sur la crate `wlmouse-core` du dépôt
[joaquimoiio/softwares](https://github.com/joaquimoiio/softwares) (licence MIT),
utilisée comme dépendance git épinglée sur un commit précis.

## Compilation

```sh
cargo build --release
```

Le binaire se trouve ensuite dans `target/release/wlmouse-tray`.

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
60 % en charge, 15 %, en veille, débranché, 100 % en charge) :

```sh
cargo run --release -- --simulado
```

`--hidraw` lit la vraie souris toutes les 30 secondes (câble préféré au
récepteur). Expérimental : il n'y a pas encore de verrou partagé avec le
configurateur `wlmouse-app`, éviter de lancer les deux en même temps.

## Licence

MIT
