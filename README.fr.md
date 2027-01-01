# <img src="docs/icon.svg" width="30" height="30" alt=""> Basalt Control

Un petit panneau de contrôle web pour [Basalt-RTX40](https://github.com/FahadAlAlawi/basalt-RTX40), le moteur LLM local pour cartes RTX 40. Il tourne sur le PC qui porte la carte graphique et s'utilise depuis un navigateur : sur ce PC par défaut, ou depuis une autre machine du réseau local une fois que vous l'autorisez.

**Site : [basalt-control.vincidev.com](https://basalt-control.vincidev.com)** · *[English version](README.md)*

Basalt Control est un projet indépendant : il ne fait pas partie de Basalt et n'est pas maintenu par ses auteurs.

![La fiche de synthèse du banc d'essai : trois profils comparés, avec un score global et des poids réglables](docs/benchmark.fr.png)

*La fiche de synthèse d'un passage du banc d'essai : trois profils comparés sur une RTX 4080 SUPER (16 Go).*

## Ce qu'il fait

- **Profils** : décrire comment Basalt est lancé (packs, contexte, réglages du moteur et du serveur), vérifier un profil avant de le démarrer, démarrer ou arrêter le moteur. Un seul profil tourne à la fois ; rien n'est démarré ni arrêté à votre insu.
- **Interrupteur « occupé »** : un bouton marque le PC occupé (pour un jeu, par exemple). Basalt est arrêté, rien ne le démarre, et son port répond clairement « PC occupé » (HTTP 503 avec l'en-tête `X-Basalt-Control: busy`, au format d'erreur d'OpenAI, sans clé) tant que l'état n'est pas levé. L'état survit à un redémarrage.
- **Suggestions** : propose des réglages pour un pack d'après ce qu'a la machine (VRAM, RAM, cœurs). Ce sont des estimations tirées de la documentation de Basalt : un conseil, jamais une obligation.
- **Modèles** : liste les packs sur le disque, cherche sur Hugging Face les packs déjà convertis pour Basalt et dit comment chacun conviendrait à la machine, les télécharge, et convertit des fichiers GGUF ou des checkpoints avec le convertisseur de Basalt. Les fichiers de travail restants (sources, GGUF, téléchargements interrompus) sont listés et peuvent être supprimés.
- **Console** : la console web de Basalt, affichée dans un onglet, sans seconde identification.
- **Banc d'essai** : envoie les mêmes requêtes à plusieurs profils l'un après l'autre et compare vitesse et résultats, avec une fiche de synthèse : un score global tiré de trois notes (qualité du code, qualité des appels d'outils, rapidité) dont vous choisissez les poids. Il comprend un test de vitesse sur réponse longue, un champ pour une requête personnelle, et trois benchmarks publics : HumanEval+ et MBPP+ ([EvalPlus](https://github.com/evalplus/evalplus)) et les catégories à un tour de [BFCL v4](https://github.com/ShishirPatil/gorilla) pour les appels d'outils. Un profil qui contient plusieurs modèles demande lesquels tester : chacun fait une colonne, et Basalt passe de l'un au suivant sans redémarrer.
- **Réglage** : trouve les options du moteur qui rendent un modèle le plus rapide sur cette machine. Le modèle est démarré une fois tel que le profil le décrit, puis une fois par valeur candidate de chaque réglage coché (fils d'exécution et cœurs des experts, part du processeur dans le prompt, table n-gram sur SSD ou en RAM, fenêtre de brouillon…), et mesuré à chaque fois: vitesse d'écriture sur une longue réponse et sur du code rendu avec une petite modification, vitesse de lecture sur un long texte. Le profil est d'abord mesuré trois fois, et l'écart entre les trois fixe ce qu'une valeur doit gagner pour être gardée (2 % au moins) ; une valeur qui gagne autant est mesurée une seconde fois, juste après ce qui est gardé, et n'est gardée que si le gain tient. À la fin, le profil tel qu'il est et les réglages suggérés sont mesurés de nouveau l'un après l'autre, et le résultat dit si le gain a tenu. Vous pouvez ajouter vos propres réglages à la liste, par leur nom avec les valeurs à essayer. Les requêtes utilisées pour les mesures (la question, le code à rendre, le texte à lire) et le gain minimal peuvent être remplacés par les vôtres, depuis le bouton à roue crantée de l'onglet. Les réglages qui peuvent changer les réponses (format du KV, routage avec perte) sont listés à part et laissés de côté sauf s'ils sont cochés. Le résultat est une suggestion: le profil ne change que lorsque vous l'appliquez, au profil ou à une copie.
- **Analyse** : sur un réglage ou un banc d'essai, un bouton demande au modèle chargé dans Basalt de lire le résultat et de dire ce qu'il montre : ce qui est mesuré, ce qui n'est qu'une piste, quoi essayer ensuite. L'application prépare elle-même les faits (tableaux de vitesses, réglages des profils et leurs différences, passages précédents, lignes du journal du moteur sur la mémoire) ; le modèle ne fait que les interpréter, et vous pouvez poser des questions de suivi. Rien ne sort de la machine, et le texte est un avis : les chiffres restent la référence.
- **Système** : liste les programmes en mémoire avec la RAM qu'ils occupent et peut fermer une application pour la libérer (tout de suite : ce qu'elle n'avait pas enregistré est perdu), vérifie les prérequis de Basalt, montre versions et dossiers, les réglages de sécurité en vigueur et la clé d'API à donner aux programmes qui utilisent le modèle.
- **Langues** : anglais et français, au choix depuis l'en-tête de la page.

## Prérequis

- Un PC avec une carte NVIDIA RTX 40 et une version de Basalt-RTX40 extraite. Basalt Control a été écrit et testé avec Basalt-RTX40 v0.3.18 et v0.3.20 ; il n'a pas été essayé avec le Basalt d'origine.
- **Windows** est le système où Basalt Control est utilisé et testé. **Linux** est une première étape : il s'y compile, y passe ses tests et s'y lance, et le démarrage et l'arrêt d'un moteur ont été vérifiés avec un programme de remplacement, mais il n'a pas encore tourné avec un vrai Basalt et une carte graphique (voir « Linux » plus bas).
- [uv](https://docs.astral.sh/uv/), dont le convertisseur de Basalt a déjà besoin. Le banc d'essai s'en sert pour lancer ses vérifications.
- Un [Rust](https://rustup.rs/) stable récent pour compiler (développé avec la version 1.99 ; les versions plus anciennes n'ont pas été essayées).

## Compiler et lancer

```
cargo build --release
target\release\basalt-control.exe
```

Le premier lancement écrit `config.json` dans le dossier de données (`%LOCALAPPDATA%\basalt-control` sous Windows, `~/.basalt-control` ailleurs ; `--data-dir DOSSIER` en choisit un autre). Sous Windows le programme n'a pas de fenêtre de console : ouvrez ce fichier pour lire le jeton. Modifiez-le au besoin, puis relancez :

| Clé | Rôle | Valeur par défaut |
|---|---|---|
| `listen` | Adresse de la page de contrôle. Par défaut cette machine seulement ; mettre `0.0.0.0:8787` pour y accéder depuis une autre | `127.0.0.1:8787` |
| `token` | Jeton d'accès de la page, créé au premier lancement | aléatoire |
| `api_key` | Clé d'API que Basalt demande à ses clients, créée au premier lancement. Sans cette clé, le jeton est utilisé | aléatoire |
| `allow_code_tests` | Autorise le banc d'essai à exécuter le code écrit par le modèle | `false` |
| `allow_converter_args` | Autorise des arguments libres pour le convertisseur de Basalt | `false` |
| `pack_author` | Auteur Hugging Face dont les packs sont listés en premier | `FahadAlAlawi` |
| `release_repo` | Dépôt GitHub dont les versions sont surveillées | `FahadAlAlawi/Basalt-RTX40` |
| `basalt_dir` | Version de Basalt-RTX40 extraite | `~/opt/basalt-rtx40` |
| `store_dir` | Où les packs sont téléchargés et convertis | `~/models/basalt` |
| `basalt_port` | Port d'écoute de Basalt | `8080` |
| `console_port` | Port de la console Basalt relayée (0 : désactivée) | `8788` |
| `hf_token` | Jeton Hugging Face, pour les dépôts à accès restreint | aucun |
| `autostart_profile` | Profil lancé au démarrage de l'application, par identifiant ou par nom. Sans cette clé, rien ne démarre tout seul. Se choisit aussi dans l'onglet Système | aucun |
| `language` | `en` ou `fr` | `en` |

Ouvrez ensuite `http://127.0.0.1:8787` (ou `http://<adresse-du-pc>:8787` une fois `listen` ouvert au réseau) et collez le jeton. Pour qu'il tourne en permanence, lancez-le à l'ouverture de session, par exemple avec une tâche planifiée.

Les programmes qui utilisent le modèle (un éditeur, un agent) se connectent à Basalt lui-même, sur `basalt_port`, avec la clé d'API : l'onglet « Système » l'affiche. Un profil doit être marqué comme joignable sur le réseau pour que Basalt réponde aux autres machines.

Un `config.json` écrit par une version antérieure n'a pas de `api_key` : le jeton continue de servir de clé d'API tant que vous n'en ajoutez pas. Les autres nouvelles clés prennent leur valeur par défaut.

## Linux

```
cargo build --release
./target/release/basalt-control
```

- L'affinité processeur d'un profil est appliquée avec `taskset` (util-linux).
- Le dossier de données, `config.json` et le fichier de la clé d'API ne sont lisibles que par leur propriétaire.
- Pour le lancer au démarrage, un service utilisateur convient, par exemple `~/.config/systemd/user/basalt-control.service` :

```
[Unit]
Description=Basalt Control
After=network-online.target

[Service]
ExecStart=%h/basalt-control/basalt-control
Restart=on-failure

[Install]
WantedBy=default.target
```

  puis `systemctl --user enable --now basalt-control` (et `loginctl enable-linger $USER` pour qu'il tourne sans session ouverte). Ce fichier est un exemple et n'a pas été testé.
- Les retours de personnes qui l'utilisent avec Basalt sous Linux sont les bienvenus.

## Sécurité

À lire avant d'ouvrir la page au-delà de votre propre machine. Pour signaler une faille, voir [SECURITY.md](SECURITY.md).

Ce qui protège la machine :

- Par défaut, la page ne répond que sur cette machine. L'ouvrir au réseau est un choix fait dans `config.json`.
- La page et son API demandent le jeton. Le jeton circule en HTTP simple : utilisez la page sur un réseau de confiance, jamais sur Internet. Pour tout autre cas, placez-la derrière un VPN ou un proxy inverse avec TLS.
- La clé d'API de Basalt est un secret à part. Un programme qui ne fait que parler au modèle (un éditeur, un agent) reçoit la clé d'API, qui n'ouvre pas la page de contrôle.
- Un profil ne peut diriger Basalt que vers des fichiers du dossier de modèles et de la version de Basalt : un réglage qui désigne un fichier, un dossier ou un programme ailleurs est refusé.
- Les deux capacités les plus risquées sont désactivées tant que `config.json`, sur la machine, ne les active pas, et la page ne peut pas le changer : exécuter du code écrit par un modèle (`allow_code_tests`) et passer des arguments libres au convertisseur (`allow_converter_args`).
- Les jeux de tests publics sont comparés à une empreinte SHA-256 fixe avant d'être conservés ou utilisés, car les tests d'un banc de code sont exécutés comme du Python.

Ce que le jeton permet encore, par conception :

- Démarrer et arrêter Basalt avec n'importe quel profil, télécharger des fichiers de modèles depuis Hugging Face dans le dossier de modèles, lancer dessus le convertisseur de Basalt, et y supprimer packs et fichiers de travail.
- Atteindre l'API et la console de Basalt à travers le relais. Ce qu'elles permettent relève de Basalt et n'est pas limité par ce programme.
- Avec `allow_code_tests` activé, le banc d'essai **exécute du code écrit par le modèle** sur le PC, dans un dossier à part et avec une limite de temps, mais sans bac à sable. Les contrôles d'appels d'outils (BFCL) n'exécutent rien.

Le jeton reste donc un secret à protéger : il commande le GPU, l'espace disque du dossier de modèles et les programmes de la version de Basalt.

## À propos du banc d'essai

- Les requêtes partent à température 0 ; deux passages peuvent tout de même différer un peu.
- Les benchmarks publics gardent leurs problèmes et leurs règles de réussite d'origine, mais avec le lanceur et les consignes de ce projet : les scores ne sont donc pas strictement comparables aux classements publiés.
- Trois problèmes dont la solution de référence échoue elle-même sous Windows sont écartés (HumanEval/32, Mbpp/590, Mbpp/596).
- Les catégories de BFCL à plusieurs tours, mémoire et recherche web ne sont pas incluses.
- Sans `allow_code_tests` dans `config.json`, les bancs de code (HumanEval+, MBPP+) ne mesurent que la vitesse : les réponses ne sont pas exécutées, et la note de qualité du code reste vide. Les contrôles d'appels d'outils n'ont besoin de rien.
- Les jeux de données sont téléchargés à la demande depuis Hugging Face (EvalPlus) et GitHub (BFCL, à un commit fixe) ; les deux sont sous licence Apache-2.0. Chaque jeu doit correspondre à l'empreinte SHA-256 avec laquelle cette version a été vérifiée : si sa source est mise à jour, le téléchargement est refusé jusqu'à ce qu'un Basalt Control plus récent suive.
- Le score global dépend des poids et des profils du passage (la rapidité est relative au plus rapide) : les scores de passages différents ne se comparent pas. Le vérificateur d'appels d'outils suit les règles du `ast_checker.py` de BFCL.

## Développement

```
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
cargo run -- --data-dir ./dev-data
```

Les mêmes vérifications tournent sous Linux et Windows à chaque push et pull request (`.github/workflows/ci.yml`), avec un audit des dépendances.

La page tient en un seul fichier, `ui/index.html`, intégré au binaire. Les textes sont écrits en anglais dans le code ; le français se trouve dans le dictionnaire `FR` de la page et en second argument de `tr!` / `pick` dans les sources Rust (`src/i18n.rs`).

## Licence

[MIT](LICENSE). Le vérificateur d'appels d'outils, `src/bfcl_check.py`, suit des règles du Berkeley Function Calling Leaderboard (Apache-2.0), comme l'indique son en-tête.
