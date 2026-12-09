# Die ARCADE-Chain: wie sie funktioniert und wie ArcadeOS sie nutzt

Für Menschen und Agents, die an ArcadeOS arbeiten. Stand 2026-12-07. Quellen: arcade-v1 (MIT, lokal unter
`/root/repos/arcade-v1.20261130`): `docs/ARCADECHAIN.md` (Entwurf + §14 „Regeln wie gebaut“), `docs/HOMECHAIN.md`,
`docs/FOGSTORE.md`, `crates/arcade-arc` (Konsens), `crates/arcade-ledger` (Ledger), `crates/arcaded` (Dienst).
Bei Widerspruch gilt der Code von arcade-v1. „Martin“ in den Quellen ist der Entscheider bei arcade-v1.

## 1. Was die ARCADE-Chain ist

- Eigene Coin-Chain **ARCADE** der Arcade-Netzwerks (8 Nachkommastellen, 1 ARCADE = 10^8 Einheiten).
  Blockzeit 2,5 min, 50 ARCADE pro Block für immer, kein Premine.
- Bezahlt wird **Speicher**: Arcades halten Kopien der Chains und Indizes des Mesh (versiegelt mit eigenem Schlüssel),
  werden geprüft (Audits, Serving-Checks) und nach geprüften Bytes bezahlt.
- **Kein Proof of Work.** Der Schreiber des nächsten Blocks wird ausgelost, gewichtet nach geprüftem Speicher
  (ECVRF über ed25519 = Mesh-Schlüssel der Arcade), dazu ein **Zeitbeweis** (Chia-Klassengruppen-VDF, Wesolowski) auf
  jedem Block, damit Geschichte nicht schnell neu geschrieben werden kann.
- Netze: `arctest` (öffentliches Testnet, läuft; Netz-Tag `ARCADE/arctest`) und `arc` (Mainnet, Block 0 geplant
  2027-01-01). Adressen Testnet: P2PKH-Version `0x53`, P2SH `0x57`.
- **Heimat-Chain (HOMECHAIN.md, 2026-11-15):** ARCADE testnet ist die Chain des Ledgers: @tags, Profile, Follows,
  Posts/Feed, Nachrichten, verknüpfte Wallets, Repos (Arcade Git), App-Store-Standard. Pepecoin testnet ist nur noch
  eine geteilte Coin-Chain wie andere.

## 2. Block und Konsens (Kurzform, Details ARCADECHAIN.md §14)

- **Hash:** `H(label; teile) = SHA-256(netz-tag ‖ "/" ‖ label ‖ 0x00 ‖ teile)`. Zahlen little-endian, Merkle nach RFC 6962.
- **Header:** version, height u64, prev, time u64, tx-root, storage-root, Schwierigkeit D u128, Schreiber-Schlüssel,
  beanspruchtes Gewicht, VRF-Beweis, Zeitbeweis, optional Draw-Seed-Zeitbeweis, Signatur.
  **Block-ID = double SHA-256 ohne Signatur.**
- **Zwei Teile pro Block:** (1) Coin-Transaktionen im **Dogecoin-Legacy-Format** (P2PKH, P2SH, bare Multisig, …),
  (2) **Storage-Section** (Katalog, Registrierungen, Audit-Antworten, Auszahlung) – keine Coins, keine Gebühren.
- **Block 0 hat keine Transaktionen.** Er ist nur Zahlen (Zeit, Listen-Hashes, zwei Bitcoin-Beacons, Start-D, beim
  Testnet zusätzlich der Hash des Ledger-Snapshots). Seine ID rechnet jede Arcade selbst aus. **Niemand verleiht
  Block 0** (Anfrage gibt „Block not found“).
- **Branch-Wahl:** mehr Gesamt-D, dann kleinere Score-Summe, dann kleinere ID. Reorgs tiefer als 100 Blöcke werden
  nicht genommen.
- **Regel-Versionen statt App-Versionen** (`Net::rules`, Höhe pro Version). arctest: 3 ab 0 (Blobs), 4 ab 1 000
  (u. a. Repo-Push mit Basis-Prüfung), 5 ab 2 150 (Fog-Storage: Blöcke ohne Blob-Bytes gültig), 6 und 7 später
  (`RULES_V6_HEIGHT`, `RULES_V7_HEIGHT` in `arcade-arc/src/params.rs`). Jeder Mesh-Rahmen trägt `pv` und `rules`.
- **Coins:** Coinbase zahlt zuerst genau die geschuldeten Auszahlungen, dann 1 ARCADE an den Schreiber; reif nach 100
  Blöcken; jede ausgebbare Ausgabe ≥ 0,001 ARCADE. Gebühren gehen in den Pot.

## 3. Blobs (Dateien auf der Chain)

- Ein Blob wird in einer Transaktion angekündigt: Ausgabe `OP_RETURN "ablb" ‖ root(32) ‖ len(8 LE) ‖ class(1) ‖
  encoding(1: 0 roh, 1 gzip) ‖ type`. **Blob-ID = `H(net, "blob", root ‖ len)`**, root = Merkle über 127-Byte-Blätter (`sloth::DATA_LEAF`, das letzte mit Nullen aufgefüllt).
  So kann jede Arcade Bytes prüfen, die sie von irgendwem bekommt. Größe bis 4 MB (große Blobs bis 100 MB über
  eigene Regeln, ARCADECHAIN.md §15.6).
- **Fog-Storage (ab Regel 5):** Blöcke sind auch ohne Blob-Bytes gültig. Ein Block, der Bytes nicht mitbringt, trägt
  Länge 0 + ID. **Geliehene Blöcke bringen in der Praxis keine Blob-Bytes mit.** Die Bytes halten die Arcades, die
  sie gespeichert oder angesehen haben. Klassen: Temporary, Release, Permanent, Boost (Kopien-Untergrenze, Preis).
- **Bytes holen** geht über das Mesh (siehe 6., `bq`).

## 4. Arcade-Transaktionen und Ledger (arcade-ledger)

- **Erkennen:** Class C = Ausgabe `OP_RETURN "arcd" ‖ nutzlast` (Kotia: OP_RETURN bis 10–15 kB). Class B = Ausgabe an
  die Marker-Adresse (P2PKH von hash160("DogecoinArcade Class B marker v1")) + bare Multisig mit verschleierten Daten.
- **Absender:** Class C = Adresse der **Ausgabe, die der erste Input ausgibt** (nur P2PKH/P2SH); Class B = Adresse mit
  dem meisten Input-Wert. Man braucht also die **vorherigen Ausgaben** (Wert + Skript), nicht nur scriptSig.
  **Empfänger (reference):** die eine Ausgabe-Adresse ≠ Marker, bei mehreren die letzte, die nicht der Absender ist.
- **Nutzlast:** `version u16 BE ‖ typ u16 BE ‖ …` (Omni-artig). **Typ 200 = AnyData**, deren Daten:
  - `"INSC" 01 01 …` Inschrift-Stück (Apps), `01 02` Transfer, `01 05–08` Markt (Swap, Offer, Ask, Bundle),
  - `"INSC" 01 03 len tag` **@tag-Claim**, `01 04` Transfer (an reference), `01 20` Check-in, `01 21` Commitment,
  - `"REPO" op …` **Repositories** (nur ARCADE), `"A://" …` Profile/Posts/Follows/Kontakte/Reaktionen (APROTO.md).
- **Ledger-Start:** Block 0 nennt einen **Snapshot der Heimat-Chain** (`Genesis::ledger`, SHA-256). Datei beim Testnet:
  `crates/arcaded/arctest-ledger.json` (sha256 `4b25079a…`), JSON `{chain, height, block, tags, tokens, balances}`.
  Vor Block 1 werden dessen @tags (über 300, z. B. strawberry, maya_mesh, thinkpad), Tokens und Guthaben übernommen,
  @tags **ohne Ablauf-Uhr** (Zeile `{"a", "t":"snapshot", "h":0, "p":i}`). **Ohne Snapshot fehlen die meisten @tags
  und damit die meisten Repos.**
- **@tag-Ablauf (nur ARCADE, tags.rs + engine.rs):** jede Arcade-Transaktion des Besitzers ist Aktivität. 365 Tage ohne
  Aktivität + 30 Tage Gnade → freigegeben. Danach 576 Blöcke (1 Tag) Reveal-Fenster: Claim nur mit Commitment
  `sha256("arcade tag commit"0 tag 0 address 0 salt 0)` aus einem früheren Block, das früheste gewinnt; danach wieder
  „wer zuerst claimt“. Check-in kostet ≥ 0,1 ARCADE Gebühr.
- **Repositories (repos.rs):** Name `@owner/name`. Ops: 1 push (Name, Manifest), 2 maintainer, 3 fork, 4 Issue/PR öffnen
  (Text als Blob), 5 Kommentar/Review, 6 Status (open/closed/merged), 7 push onto (ab Regel 4: mit Basis, ohne
  `force` abgelehnt, wenn die Basis nicht der aktuelle Stand ist; op 1 macht ab da nur neue Repos). Pushen dürfen nur
  Besitzer und Maintainer; Absender braucht ein @tag.
- **Git-Daten:** Manifest-Blob `{git:"manifest", name, head, refs, packs:[{name, pack, idx}], prev, time}`, Packs =
  Git-v2-Pack + Index als Blobs.

## 5. Leihen (ARCADECHAIN.md §14.14)

- Eine Arcade ohne eigene ARCADE-Chain **leiht** sie wie eine Coin-Chain über das Mesh (Rahmen `cr`, Angebot nennt
  Block 0). Eigene Calls: `arcade_headers [from, count]` (≤ 500), `arcade_coinscan`.
- Der Leiher **prüft alle Köpfe selbst** (Signatur, Auslosung, Zeitbeweis, D, Draw-Seed) und nimmt einen Block nur,
  wenn seine ID die der Köpfe an der Höhe ist und Transaktionen/Storage zu den Roots passen.
- **Was er glaubt:** dass Transaktionen eines Blocks gültige Coins ausgeben (Schreiber mit Gewicht müsste lügen), dass
  ein Coin-Scan nichts weglässt, dass es keinen besseren Branch gibt, den kein Verleiher zeigt.
- arcade-v1 als Leiher fragt Ledger-Lesungen (Repos, Profile, …) bei einem Verleiher (`explorer.arc_ledger`), ungeprüft.
  **ArcadeOS rechnet seinen Ledger selbst** (siehe 7.).

## 6. Mesh-Rahmen der ARCADE-Chain (`t:"ac"`)

- Jeder Rahmen: `{t:"ac", op, g:<Block-0-ID hex>, pv:1, rules:[[version, höhe], …], …}`. Fremde `g` / zu altes `pv`
  werden ignoriert.
- Ops u. a. `tip`, Köpfe/Blöcke, Transaktionen, `bl` (Blob-Stücke einer wartenden Transaktion), **`bq`** (Blob-Stück
  fragen) und `a` (Antwort).
- **Blob holen:** Frage `{op:"bq", id:<n>, b:<blob-id hex>, at:<versatz>}`, Antwort `{op:"a", id:<n>, len, kind, gz?}`
  + bis 48 000 Bytes oder `{err:"not here"}`. Bis 16 Stücke gleichzeitig. Wer einen Blob angesehen hat, behält und
  liefert ihn (auch Arcades, die nur leihen).

## 7. ARCADE in ArcadeOS (Stand 2026-12-07)

| Teil | Wo | Was |
|---|---|---|
| Köpfe + Blöcke prüfen (geliehen) | `admin/src/arc.rs` | `arctest.json` eingebaut, Zeitbeweis mit Chias VDF, `id_at`, `stored_with_blobs`, `blob_id`, `ac_head`, `ledger_hash` |
| Blöcke lesen (App-Index) | `admin/src/appnets.rs` | arctest nur, wenn Leihen für arctest an ist; Blobs aus Blöcken nach `<state>/arcblobs` |
| Blobs übers Mesh holen | `admin/src/arcblob.rs`, meshd `ext.rs` | `bq`/`a` über meshd (Art `ac` seit Commit ac40967), Bytes gegen ID geprüft |
| Ledger (@tags + Repos) | `admin/src/arcgit.rs`, `admin/src/arcl/` | eigene Berechnung aus geprüften Blöcken; `arcl/` = tags/repos/extract/payload/script aus arcade-ledger (MIT) unverändert; Snapshot `admin/src/arctest-ledger.json`; Journal für Reorgs (300 Blöcke); Zustand `<state>/arcgit.bin` |
| Lese-API für Apps | `content.rs`/`r.rs` (Port 8098) | `GET /r/git/repos?owner=`, `/r/git/repo?name=@o/n`, `/r/git/items?repo=@o/n[&number=]`, `/r/git/blob/<id>` (Antwort `{ok, result}`) |

`<state>` = `/state/arcade`. Admin-Log: `/var/log/messages` (Zeilen `arcgit:`, `arcblob:`).

**Gelernte Fallen:**
- Block 0 nicht beim Verleiher anfragen (gibt es nicht als Block); Ledger beginnt mit Block 1.
- Geliehene Blöcke bringen keine Blob-Bytes: immer über `bq` holen.
- Ohne den Genesis-Snapshot fehlen @tags → Repos werden als „records come from an @tag“ abgelehnt.
- Absender kommt aus der vorherigen Ausgabe → der Ledger führt die unverbrauchten Ausgaben der ganzen Chain mit.
- Query-Werte kommen URL-kodiert (`%40owner%2Fname`).

**Bewusst nicht (Entscheidungen des Users):**
- ~~Selbst hosten der ARCADE-Chain~~: seit 2026-12-08 läuft der eigene Knoten `arcnode` (RPC 127.0.0.1:47710).
- Unsere Blobs an andere ausliefern (`bq` beantworten): noch nicht.
- Schreiben (Push, Fork, Issues): Stufe 3, eigener Plan nötig.
- ~~Kotia als Hauptkette~~: ersetzt, ARCADE ist seit 2026-12-08 die einzige Heimat (§8). Kotia bleibt Wallet-Kette und App-Quelle.

## 8. ARCADE als Heimat (Plan `/state/log/arcade-heimat-plan-2026-12-08.md`, Stand 2026-12-08)

ARCADE testnet ist die einzige Heimat des Admins. Pepecoin testnet und Kotia sind keine Heimat mehr.

- **Heimat:** `admin/src/home.rs` nimmt Name, Einheit (tARC) und Versionsbytes aus `arc::params()`. Ein Schlüssel = eine
  Person: Adressen werden über den hash160 verglichen, Konten werden in ARCADE-Form geführt. Signiert wird wie
  arcade-v1 mit `V1_SIGN_MAGIC` = „Pepecoin Signed Message:\n“ (Besitz-Nachweis `arcade-owner\narctest\n…`).
- **Lesen:** Guthaben, Verlauf, @names, Inschriften und Apps kommen aus dem eigenen Ledger (`arcgit.rs`) und `appnets.rs`
  „arctest“. Bestätigungen kommen von arcnode `gettxheight`. Der tPEP-Indexer (chain.rs, utxo.rs, appindex.rs-Läufer)
  und der Faucet sind weg. `txread.rs` und `insc.rs` behalten das neutrale Tx-Lesen und die Inschrift-Regeln.
- **Schreiben** (`arcpay.rs`, alles wie arcade-v1.20261130): Die Box baut die unsignierte Transaktion, der Browser
  signiert, die Box prüft das Angebot und reicht bei arcnode ein (`arcwrite::broadcast`).
  - Gebühr: 2 × MIN_FEE_PER_KB = 0,002 tARC je kB, **anteilig** (`fee_for_size`).
  - Größe: wie `estimate_size`, 10 + 148 je Eingabe + (9 + Skript) je Ausgabe, Wechselgeld mitgezählt.
  - Mindestrest: DUST = 0,001.
  - Daten: Class C bis 1028 Bytes (`ARCADE_CLASS_C_MAX`). Darüber nimmt v1 Class B, arcpay lehnt ab.
  - Claim wie `build_claim`: höchstens 80 Bytes, Wechselgeld immer.
  - Inschrift-Übertragung: Datenausgabe `INSC 01 02 txid`, dann DUST an den Empfänger, Wechselgeld zuletzt.
  - Class-B-Ausgaben (Tausch-Bündel): je 0,01.
- **Bleibt:** tPEP ist weiter eine leihbare Chain (Wallet, `borrow.rs`). Ein Kotia-Testnet gibt es nicht. Tausche sind
  zu (`TRADES_OPEN = false`). Die Room-Network-Kennung bleibt „arcade-test“ wie in v1.
- **Web:** `arcade/app.js` hat ARCADE als Konto-Eintrag „arctest“. `crypto.js` nutzt als Vorgabe ARCADE (0x53) mit
  V1_SIGN_MAGIC. Die Bundles baut esbuild aus `web/src/crypto.js` in der chroot `/work/admin-js`.

## 9. Atomic Swaps – Nutzlast "SWAP" (Plan `/state/log/swap-plan-2026-12-08.md`, Stand 2026-12-09)

HTLC-Tausch zwischen tARC (arctest), tLTC (ltctest), tBTC (btctest), Kotia (kot, eigener Knoten) und Pepecoin (main,
geliehen), nur innerhalb einer Arcade. KOT und PEP sind echte Coins. Die Box haelt keine Schluessel: Browser rechnet Skript/Adresse/Betraege/Zeitsperren selbst nach
und signiert; die Box sendet nur, was signiert ist (vorab signierte Refunds und das Abholen des Makers).

AnyData-Nutzlast (wie `A://`, `INSC`), alle Zahlen big-endian; Chain-Kennung 1 = arctest, 2 = ltctest, 3 = btctest, 4 = main (Pepecoin),
5 = kot (Kotia):

| op | Name | Inhalt nach `"SWAP" 01 op` | Regeln im Ledger (admin/src/arcgit.rs `swap`) |
|---|---|---|---|
| 01 | Angebot | x u8, n u64, y u8, m u64, dmin u16 (Stunden), pubA 33 B, exp u32 (ARCADE-Hoehe) | Absender hat @name; x ≠ y; dmin 2–48; h < exp ≤ h + 7 Tage; je Maker hoechstens EIN offenes, nicht abgelaufenes Angebot |
| 02 | Annahme | offer txid 32 B, H 32 B, d u16, pubB 33 B, lock txid 32 B, vout u32, T_B u32 | Angebot offen und h ≤ exp; Annehmer hat @name und ist nicht der Maker; dmin ≤ d ≤ 48 |
| 03 | Rueckzug | offer txid 32 B | nur der Maker, nur offen |

txids stehen in Anzeige-Reihenfolge (wie im Explorer). Tabellen: `swap` (txid -> Zeile), `swap_by` (Adresse|00|txid).

HTLC (P2SH auf ARCADE, Pepecoin und Kotia, P2WSH auf tLTC/tBTC; Kotia mit Transaktionszeit im Signatur-Hash):
`OP_IF OP_SIZE 32 OP_EQUALVERIFY OP_SHA256 <H> OP_EQUALVERIFY <Empfaenger> OP_ELSE <T> OP_CLTV OP_DROP <Refund> OP_ENDIF OP_CHECKSIG`.
Ablauf: B (Taker) sperrt m von y fuer A mit T_B ≈ 2d+2 h und schreibt die Annahme; A sperrt n von x fuer B mit
T_A ≈ d h (binnen 2 h, nur wenn bis T_B noch T_A + max(4 h, d/2) bleibt); B holt mit S ab; die Box setzt S in A's
vorab signiertes Abholen ein. Zeitsperren in Bloecken mit 25 % Aufschlag. Schluessel je Swap: m/24946'/1'/idx'
(idx = 31 Bit aus sha256(label)); S = HMAC-SHA256(Taker-Schluessel, offer txid). Code: admin/src/swaps.rs, web/arcade/swap.js.

Pepecoin und Kotia haben kein `getspender`: dort liest `admin/src/chainwatch.rs` jeden Block und findet Sperre, Ausgabe und
Secret selbst (Stand in `swapblocks-<net>.json`). Geliehene Bloecke zaehlen nur mit geprueftem AuxPoW, Verkettung, genauer
Schwierigkeit, Zeit und BIP34-Hoehe; der Anfang braucht zwei einige Teiler, ein anderer Zweig mehr Arbeit, und die Hoehe
gilt nur, solange der letzte Block hoechstens 1 h alt ist. Gesendet wird an alle Teiler. Bestaetigungen: PEP 10, KOT 10.
