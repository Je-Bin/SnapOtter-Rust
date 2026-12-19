# Front statique

Ce repertoire contient le build statique amont (`apps/web/dist` de
SnapOtter 2.4.0), que le serveur Rust sert en repli des routes de page.

Le build est versionne : un clone du depot reconstruit l'image avec le
meme front, sans avoir besoin du conteneur amont. Il a ete produit par :

```bash
# depuis un clone de l'amont (https://github.com/snapotter-hq/SnapOtter)
pnpm install --frozen-lockfile
pnpm --filter @snapotter/web build
cp -R apps/web/dist/. <snapotter-rust>/web/
```

Le front amont est AGPL-3.0, comme le reste du projet : voir `LICENSE` et
`NOTICE`. Son code source est celui de l amont, publie dans son depot.

Sans ce build, l'API fonctionne seule (elle est alors servie sur la
racine) ; c'est le comportement de repli du serveur.
