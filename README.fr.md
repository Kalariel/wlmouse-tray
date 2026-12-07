*[English version](README.md)*

# wlmouse-tray

Petit démon qui affiche le niveau de batterie d'une souris **WLMOUSE Beast Max**
dans la zone de notification (KDE Plasma 6 / Wayland, via StatusNotifierItem).

- L'icône affiche directement le pourcentage, colorée selon le niveau.
- Un cadre doré l'entoure pendant la charge, et un « zz » s'affiche quand la
  souris est en veille.
- Des notifications de bureau préviennent quand la batterie descend à 20 %
  puis à 10 % ; elles se réarment au-dessus de 25 %.
- Un clic gauche sur l'icône relit la batterie sans attendre ; le clic droit
  ouvre le menu, qui permet de changer l'étage de DPI, le profil et la
  fréquence d'interrogation (polling), et de lancer le configurateur
  officiel s'il est installé.
- Le démon suit la souris branchée par câble ou par le récepteur sans fil, et
  bascule tout seul de l'un à l'autre.
- Un service systemd utilisateur le lance avec la session graphique.
- L'interface est en français quand la langue du système est le français,
  en anglais sinon ; le menu permet aussi de choisir la langue (voir
  « Langue » ci-dessous).

## Crédits

La communication avec la souris repose sur la crate `wlmouse-core` du dépôt
[joaquimoiio/softwares](https://github.com/joaquimoiio/softwares) (licence MIT),
utilisée comme dépendance git épinglée sur un commit précis.

## Compilation

```sh
cargo build --release
```

Le binaire se trouve ensuite dans `target/release/wlmouse-tray`.

## Installation

Tout se fait dans le compte de l'utilisateur, sans `sudo` (sauf, au besoin,
la règle udev ci-dessous).

1. Compiler et installer le binaire dans `~/.cargo/bin/` :

   ```sh
   cargo install --path . --locked
   ```

2. Installer le service systemd utilisateur, qui lance le démon avec la
   session graphique (Plasma 6 atteint `graphical-session.target`) et le
   relance en cas de plantage. Quitter d'abord toute instance lancée à la
   main (clic droit → « Quitter »), sinon deux icônes s'affichent :

   ```sh
   mkdir -p ~/.config/systemd/user
   cp contrib/wlmouse-tray.service ~/.config/systemd/user/
   systemctl --user daemon-reload
   systemctl --user enable --now wlmouse-tray.service
   ```

   Le service suppose le binaire dans `~/.cargo/bin/wlmouse-tray` ; si
   `CARGO_INSTALL_ROOT` ou `CARGO_HOME` pointe ailleurs, adapter la ligne
   `ExecStart=` de la copie.

3. Suivre les messages du démon :

   ```sh
   journalctl --user -u wlmouse-tray -f
   ```

   (`systemctl --user status wlmouse-tray` pour l'état du service.)
   Clic droit → « Quitter » arrête le démon sans qu'il soit relancé ; il revient à
   la session suivante, ou avec `systemctl --user start wlmouse-tray`.

Pour mettre à jour : relancer `cargo install --path . --locked`, puis
`systemctl --user restart wlmouse-tray`.

### Accès à la souris

Le démon ouvre les nœuds `/dev/hidraw*` de la souris en lecture et en
écriture. Vérifier avec `ls -l /dev/hidraw*` : s'ils sont par exemple
`crw-rw---- root users` et que l'utilisateur est dans le groupe `users`
(`id`), il n'y a rien à faire. Sinon, la règle udev proposée par
[joaquimoiio/softwares](https://github.com/joaquimoiio/softwares) donne
l'accès à l'utilisateur de la session (c'est la seule étape qui demande
`sudo`) :

```
# /etc/udev/rules.d/70-perifericos-hid.rules
KERNEL=="hidraw*", ATTRS{idVendor}=="36a7", TAG+="uaccess"
```

puis `sudo udevadm control --reload && sudo udevadm trigger` (ou
débrancher et rebrancher le récepteur).

### Désinstallation

```sh
systemctl --user disable --now wlmouse-tray.service
rm ~/.config/systemd/user/wlmouse-tray.service
systemctl --user daemon-reload
cargo uninstall wlmouse-tray
```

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

Un clic gauche sur l'icône demande une lecture tout de suite ; le clic droit
ouvre le menu (voir « Menu » ci-dessous). Pas de notification ni de
message : l'icône se met à jour avec le résultat. La lecture suit presque
les mêmes règles que les autres : si la précédente commande date de moins
d'une seconde, si `wlmouse-app` tourne ou si le verrou ci-dessous est pris,
elle attend que la voie soit libre (vérifié chaque seconde) puis part
d'elle-même. Plusieurs clics rapprochés ne donnent
qu'une lecture ; une souris en veille répond « en veille », sans nouvel
essai. Souris non détectée, le clic relance simplement la recherche.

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

### Menu

Le clic droit ouvre le menu : l'état de la batterie, puis trois
sous-menus, puis « Ouvrir le configurateur » (si disponible),
« Language / Langue » et « Quitter ».

- **DPI** : les étages de DPI du profil actif, tels que réglés dans la
  souris (« 800 », ou « 800×600 » si X et Y diffèrent) ; l'étage actif est
  coché. Choisir un étage l'active ; la table elle-même n'est jamais
  modifiée. Un appui sur le bouton DPI de la souris est suivi aussitôt.
- **Profil** : les trois profils de la souris. Les noms d'usine ne sont pas
  lisibles, ils s'affichent donc souvent « Profil 1 », « Profil 2 »,
  « Profil 3 ». Après un changement de profil, ses DPI et son polling sont
  relus.
- **Polling** : 125, 250, 500 et 1000 Hz par le câble ; par le récepteur
  sans fil, 2000, 4000 et 8000 Hz en plus. Les récepteurs 4K et 8K ayant le
  même identifiant USB, impossible de les distinguer : tous les taux sont
  proposés, et la souris refuse ceux que son récepteur ne gère pas (le refus
  est noté dans le journal, le réglage ne bouge pas).

La coche ne bouge qu'une fois le réglage confirmé par la souris : un choix
refusé ou perdu laisse le menu tel qu'il était. Comme le clic gauche, un
changement attend au plus une seconde après la commande précédente, et
deux choix rapprochés dans le même sous-menu n'envoient que le dernier.

Les sous-menus sont grisés tant que les réglages ne sont pas connus, quand
la souris est en veille ou absente, quand le verrou est pris par un autre
programme et tant que `wlmouse-app` tourne. Dans ce dernier cas, un
changement demandé est abandonné (et noté dans le journal) plutôt que
gardé pour plus tard ; le menu revient environ une seconde après la
fermeture de l'application, et tous les réglages sont alors relus, puisque
l'application a pu les modifier.

**Ouvrir le configurateur** n'apparaît que si un exécutable `wlmouse-app`
se trouve dans le `PATH` du démon. Lancé à la main, c'est celui du
terminal ; sous le service systemd, c'est celui du gestionnaire systemd de
l'utilisateur, qui peut ne pas contenir `~/.local/bin`. Pour l'y ajouter,
`systemctl --user edit wlmouse-tray`, puis dans la section `[Service]` :
`Environment=PATH=%h/.local/bin:/usr/local/bin:/usr/bin` (à adapter).
Le démon lance le configurateur sans shell ; les sous-menus se grisent
pendant qu'il tourne. Sous le service, il le lance via
`systemd-run --user --scope` dans une unité à part : quitter ou redémarrer
le démon ne le ferme pas. Si `systemd-run` est introuvable, il le lance
directement, et le configurateur s'arrête alors avec le service (le
journal le signale).

Limite connue : on ne sait pas encore si la souris garde l'étage de DPI,
le profil et le polling choisis après un débranchement ou un changement de
récepteur. Le démon relit tout à chaque nouvelle connexion, le menu
montre donc toujours ce que la souris annonce.

### Langue

L'interface (menu, infobulle, notifications, `--help`) est en français
quand la langue du système est le français, en anglais sinon. La langue
est tirée de la première variable non vide parmi `LC_ALL`, `LC_MESSAGES`
et `LANG` ; comme avec gettext, la première entrée de `LANGUAGE` passe
devant, sauf si la locale est `C` ou `POSIX`. Les messages du journal sont
toujours en anglais.

Le sous-menu **Language / Langue** (titré dans les deux langues pour être
trouvé dans l'une comme dans l'autre) propose « Auto (système) », qui suit
les variables ci-dessus, « English » et « Français ». Le changement
s'applique aussitôt au menu et à l'infobulle, ainsi qu'aux notifications
suivantes.

Le choix est enregistré dans `$XDG_CONFIG_HOME/wlmouse-tray/config` (par
défaut `~/.config/wlmouse-tray/config`) et relu au démarrage. C'est un
fichier texte de lignes `clé=valeur` ; les lignes vides, celles qui
commencent par `#` et les clés inconnues sont ignorées :

```
# auto, en ou fr
lang=auto
```

Sans fichier, c'est `auto` ; une valeur invalide revient aussi à `auto`,
avec un avertissement dans le journal. Si le fichier ne peut pas être
écrit, le choix s'applique quand même jusqu'à l'arrêt du démon (le journal
le signale).

C'est le sous-menu qui force une langue : le choix tient quoi que dise
l'environnement. « Auto » suit l'environnement du démon ; sous le service
systemd, c'est celui du gestionnaire utilisateur, qui contient normalement
le `LANG` de la session et, sous GNOME ou Ubuntu, un `LANGUAGE` comme
`fr:en` (`systemctl --user show-environment` les affiche). Pour changer ce
que choisit « Auto » pour le seul démon,
`systemctl --user edit wlmouse-tray`, puis dans la section `[Service]` :
`Environment=LANGUAGE=fr` (ou `en`), et redémarrer le service. Régler seulement `LC_MESSAGES` ne
suffit pas quand le gestionnaire exporte `LANGUAGE`, qui passe devant ;
`Environment=LC_ALL=C` force l'anglais quoi que dise le reste.

### Alertes de batterie faible

Une notification de bureau prévient quand la batterie descend à 20 %
(« Souris Beast Max : 20 % », « Pense à la brancher. »), puis une seconde,
critique, à 10 % (« Batterie presque vide : branche-la maintenant. »).
Chacune ne
s'affiche qu'une fois ; elles se réarment seulement quand le niveau repasse
au-dessus de 25 %, pour éviter d'en recevoir une à chaque petite variation
autour du seuil ou à chaque faux contact du câble de charge. Aucune alerte
pendant la charge ; un niveau lu à 0 % est ignoré (ce n'est pas une vraie
mesure) ; une souris en veille compte avec son dernier niveau connu. Si le
démon démarre déjà sous un seuil, l'alerte correspondante s'affiche une
fois. Les seuils sont fixes pour l'instant.

Les nœuds `/dev/hidraw*` de la souris doivent être lisibles et inscriptibles
par l'utilisateur (voir « Accès à la souris » ci-dessus).

## Démonstration

Pour voir l'icône, l'infobulle et le menu sans souris, le mode démo fait
défiler des états fictifs toutes les 2 secondes (78 %, 42 % en charge, 15 %,
5 %, 100 % en charge, 42 % en veille, souris non détectée, niveau inconnu) :

```sh
cargo run --release -- --demo
```

Sous 20 % hors charge, l'élément passe en statut « NeedsAttention ».
Clic droit → « Quitter » pour arrêter.

Le mode `--simulado` branche le vrai code de lecture de la batterie sur la souris
simulée de `wlmouse-core`, dont l'état change toutes les 2 secondes (82 %,
60 % en charge, 15 %, en veille, débranché, 100 % en charge) et qui le
notifie comme la vraie souris :

```sh
cargo run --release -- --simulado
```

## Licence

MIT
