#!/usr/bin/env python3
"""Cherche les fonctions qui reprennent le verrou de la base.

Le verrou de la base est un `Mutex` standard : il n'est pas reentrant. Une
fonction qui le prend, puis qui appelle une fonction qui le prend aussi,
bloque le serveur entier. C'est ce qui faisait figer l'instance sur quatre
routes d'authentification ; le controle de vivacite l'a mis au jour.

Ce controle est statique : il relit les sources et signale tout appel a une
fonction verrouillante fait apres une prise de verrou. Il ne remplace pas le
controle de vivacite, il le complete.

Usage :
    python3 scripts/parity/lock_scan.py
"""

import os
import re
import sys

RACINE = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
SOURCES = os.path.join(RACINE, "src")

# Les fonctions qui prennent le verrou de la base.
VERROUILLANTES = [
    "effective_permissions",
    "require_permission",
    "require_user",
    "require_admin",
    "user_for_session",
    "user_for_api_key",
]


def fonctions(texte):
    """Les corps de fonctions, avec leur nom et leur ligne de depart."""
    lignes = texte.split("\n")
    index = 0
    while index < len(lignes):
        ligne = lignes[index]
        entete = re.match(r"^(pub |pub\(crate\) )?(async )?fn ([a-z_0-9]+)", ligne)
        if not entete:
            index += 1
            continue
        nom = entete.group(3)
        fin = index + 1
        while fin < len(lignes) and (lignes[fin].startswith(" ") or not lignes[fin].strip()):
            fin += 1
        yield nom, index + 1, "\n".join(lignes[index:fin])
        index = fin


def main():
    problemes = []
    for racine, _, fichiers in os.walk(SOURCES):
        for nom in fichiers:
            if not nom.endswith(".rs"):
                continue
            chemin = os.path.join(racine, nom)
            texte = open(chemin, encoding="utf-8").read()
            for nom_fonc, ligne, corps in fonctions(texte):
                if "db.lock()" not in corps:
                    continue
                position = corps.find("db.lock()")
                for autre in VERROUILLANTES:
                    for trouve in re.finditer(r"\b" + autre + r"\s*\(", corps):
                        if trouve.start() > position:
                            no_ligne = corps[:trouve.start()].count("\n") + ligne
                            problemes.append(
                                (os.path.relpath(chemin, RACINE), nom_fonc, no_ligne, autre)
                            )
    for chemin, fonction, ligne, autre in problemes:
        print("[ECART] %s:%d %s() appelle %s() apres avoir pris le verrou"
              % (chemin, ligne, fonction, autre))
    print("verrou : %d fonction(s) suspecte(s)" % len(problemes))
    return 1 if problemes else 0


if __name__ == "__main__":
    sys.exit(main())
