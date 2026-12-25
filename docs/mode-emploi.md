# Omni : mode d'emploi

Omni transforme les fichiers de **ta** copie d'un jeu en contenu pour Garry's Mod (props, playermodels, textures), en modèles glTF pour Blender et en sons. Il sert aussi de visionneuse pour n'importe quel modèle Garry's Mod, sans jeu. Rien n'est envoyé nulle part.

## Démarrer

1. Lance Omni (installeur ou archive portable).
2. *Convertir un jeu* : choisis le dossier du jeu (ou prends celui que Steam a trouvé). Omni reconnaît le moteur et prépare tout le reste tout seul : outils, noms, index, catalogues. Attends la fin du travail dans le panneau des travaux.
3. Les onglets du jeu s'ouvrent : **Modèles**, **Textures**, **Sons**, **Visionneuse**, **Exports**. Le menu du jeu, en haut à gauche, mène à sa vue d'ensemble, aux autres jeux et à la bibliothèque. Le menu ⚙, en haut à droite, contient les réglages et les mises à jour.

Garry's Mod est nécessaire pour convertir des modèles (Omni le trouve dans Steam).

## Où sont mes fichiers ?

Un seul dossier, `Documents\Omni`, deux parties :

```
Omni\
  exports\
    <jeu>\
      garrysmod-addon\   l'addon Garry's Mod (relié à garrysmod\addons par Omni)
      gltf\              un .glb par modèle, pour Blender
      sounds\            les sons exportés
      textures\          les textures exportées en PNG
      omni_<jeu>.gma     l'archive pour l'atelier
  workspace\             à ne pas toucher : réglages, catalogues, caches, outils, journaux
```

Tout ce qui t'intéresse est dans `exports`. Rien d'autre n'est écrit ailleurs (l'application elle-même ne garde aucune donnée).

**Changer d'emplacement** : Réglages, carte *Dossiers*, bouton *Déplacer…* (ou `omni-cli home set D:\Omni`). Le déplacement se fait au prochain démarrage ; ferme Garry's Mod avant. Les exports seuls peuvent aller sur un autre disque (champ *Exports*). Évite un dossier synchronisé (OneDrive) : les exports pèsent des dizaines de Go.

**Depuis une version 1.x** : installe la nouvelle version par-dessus, tes réglages, tes jeux et tes exports sont repris tels quels.

## Visionneuse sans jeu

Glisse un fichier ou un dossier sur la fenêtre, ou passe par *Ouvrir des modèles* (premier écran, ou menu du jeu). Omni ouvre :

- un fichier `.mdl` : son addon s'ouvre, le modèle sélectionné ;
- une archive `.gma` du Workshop, y compris les anciennes `_legacy.bin` ;
- le dossier d'un addon ;
- un addon déjà installé dans Garry's Mod, choisi dans la liste.

On y voit le modèle tel que GMod le charge : squelette, hitboxes, collision, animations, matériaux et textures, avec les contrôles de ses fichiers. Rien n'est modifié ; une archive `.gma` est dépaquetée une fois dans `workspace\cache`.

Pour ouvrir les `.mdl` et les `.gma` d'un double-clic, coche la case de l'installeur, ou choisis Omni dans *Ouvrir avec* de Windows.

## Convertir

- **Modèles** : coche des props (ou filtre puis « tout »), *Convertir*. L'addon est mis à jour et relié à Garry's Mod. *Ouvrir dans GMod* lance le jeu sur le modèle.
- **Playermodels** : onglet *Personnages*, construis une famille ou toutes.
- **glTF** : option dans les Réglages (*un .glb par modèle*) ou bouton dans l'inspecteur. Les modèles sont exportés en parallèle.
- **Exports** : l'addon Garry's Mod (lien avec GMod, `.gma`, addon partiel) et l'export du jeu entier (tous les props, tous les playermodels, tous les sons) sont réunis sur cette page.
- **Textures** : parcours toutes les textures du jeu, aperçu par canal, export PNG pleine résolution.
- **Sons** : *Exporter* (ogg sans réencodage et flac sans perte, ou WAV). Le dossier suit les noms du jeu, avec tags et `index.csv`.

Un seul gros travail tourne à la fois, les autres attendent dans la file. Fermer la fenêtre pendant un travail laisse Omni tourner dans la zone de notification. Les échecs sont regroupés par cause avec un bouton *Réessayer*.

## En ligne de commande

`omni-cli.exe`, à côté de `Omni.exe` (`omni-cli --help` donne toutes les commandes) :

```powershell
omni-cli view D:\Mods\addon.gma   # ouvrir un modèle, une archive ou un dossier dans la visionneuse
omni-cli home                     # où sont mes fichiers
omni-cli games                    # mes jeux ; « games add <dossier> » en ajoute un
omni-cli batch --limit 20         # convertir quelques props
omni-cli search table             # trouver un modèle et sa clé
omni-cli gltf <clé>               # l'écrire en .glb
omni-cli sounds                   # exporter les sons
omni-cli deploy                   # relier l'addon à Garry's Mod (--remove pour délier)
omni-cli gma                      # construire le .gma
```

`OMNI_HOME=<dossier>` fait travailler Omni dans un dossier jetable : pratique pour essayer sans toucher aux vrais exports.

## En cas de souci

- Garry's Mod doit être fermé pour reconvertir ou déplacer l'addon (fichiers verrouillés).
- Un chemin trop long (plus de 260 caractères) fait échouer StudioMDL : garde le dossier Omni près de la racine d'un disque si ça arrive.
- Vue d'ensemble du jeu, *Stockage et maintenance* : vider les aperçus, reconstruire les catalogues. Le journal est dans `workspace\logs`.
