# Front statique

Ce repertoire accueille le build statique amont (`apps/web/dist`), que le
serveur Rust sert en repli des routes de page.

Il n'est pas versionne : le build est un artefact. Pour l'embarquer dans
l'image :

```bash
docker exec snapotter tar -cf - -C /app/apps/web/dist . | tar -xf - -C web
```

Sans ce build, l'API fonctionne seule (elle est alors servie sur la
racine) ; c'est la configuration par defaut du depot.

Licence : le front amont est AGPL-3.0, comme le reste du projet. Voir
`LICENSE` et `NOTICE`.
