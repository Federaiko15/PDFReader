# PDF Reader

**Un lettore ed editor PDF per Linux, leggero e nativo.**
Apri i tuoi documenti, evidenziali, annotali e correggi il testo, senza abbonamenti e senza caricare niente online.

![PDF Reader con l'indice aperto e un testo evidenziato](data/screenshot.png)

Scritto in Rust con GTK4 e libadwaita; il motore PDF è [MuPDF](https://mupdf.com).

> **Versione 0.1.0**: il progetto è giovane. Prima di modificare documenti importanti, tienine una copia.

## Cosa sa fare

- **Leggere**: scorrimento fluido anche su libri di oltre mille pagine, zoom, ricerca nel testo, PDF protetti da password
- **Orientarsi**: indice del libro, miniature delle pagine, link cliccabili e ritorno al punto precedente
- **Riprendere**: all'avvio riapre l'ultimo PDF aperto, e ogni PDF riparte dal punto in cui lo avevi lasciato
- **Annotare**: evidenziare, sottolineare, barrare e aggiungere note, in quattro colori
- **Modificare**: correggere una riga esistente e aggiungere testo nuovo
- **Gestire le pagine**: spostarle, ruotarle, eliminarle
- **Tornare indietro**: annulla e ripeti per ogni modifica

## Installazione

Per ora PDF Reader si compila dai sorgenti. È stato provato solo su **CachyOS** (basata su Arch) con Wayland.

### 1. Installa ciò che serve

Servono GTK ≥ 4.16, libadwaita ≥ 1.7, Rust ≥ 1.92, un compilatore C e clang. Su Arch e derivate:

```bash
sudo pacman -S --needed git base-devel clang gtk4 libadwaita glib2-devel fontconfig desktop-file-utils rustup
```

```bash
rustup default stable
```

Se hai già installato Rust in un altro modo, togli `rustup` dal primo comando e salta il secondo.
Sulle altre distribuzioni i pacchetti equivalenti hanno nomi diversi.

### 2. Scarica e installa

```bash
git clone https://github.com/Federaiko15/PDFReader.git
cd PDFReader
./install.sh
```

La prima compilazione può richiedere qualche minuto. Lo script installa tutto in `~/.local`, senza `sudo`, e PDF Reader compare nel menu delle applicazioni.

Per aggiornare:

```bash
git pull && ./install.sh
```

### Disinstallare

```bash
rm -r ~/.local/bin/pdfreader \
   ~/.local/share/applications/io.github.federaiko15.PDFReader.desktop \
   ~/.local/share/icons/hicolor/scalable/apps/io.github.federaiko15.PDFReader.svg \
   ~/.local/share/pdfreader
```

## Come si usa

Apri un PDF dal menu delle applicazioni, trascinandolo nella finestra o dal terminale:

```bash
~/.local/bin/pdfreader documento.pdf
```

### Annotare e modificare

Gli strumenti sono nella barra in basso.

| Strumento | Come si usa |
|---|---|
| Seleziona testo | Trascina sul testo, poi `Ctrl+C` per copiare. È anche lo strumento per seguire i link |
| Evidenzia, Sottolinea, Barra | Scegli il colore e trascina sul testo |
| Aggiungi una nota | Clicca il punto della pagina e scrivi |
| Aggiungi testo | Clicca il punto, scrivi e scegli la dimensione |
| Modifica il testo esistente | Clicca una riga e correggila |

Per eliminare un'annotazione, o per riscrivere una nota, cliccala con lo strumento di selezione.
Le modifiche finiscono nel file solo quando salvi.

### Indice e pagine

`F9` apre la barra laterale:

- **Indice**: capitoli e paragrafi, se il PDF li contiene. Un clic porta al punto esatto
- **Pagine**: le miniature, con i pulsanti per spostare, ruotare o eliminare la pagina corrente

### Scorciatoie

| Tasti | Azione |
|---|---|
| `←` `→` | Pagina precedente / successiva (o spostamento laterale, se la pagina è più larga della finestra) |
| `↑` `↓` | Scorri di poco |
| `Pag↑` `Pag↓` | Scorri di quasi una schermata |
| `Inizio` `Fine` | Inizio / fine del documento |
| `Alt+←` | Torna al punto precedente dopo un salto |
| `F9` | Mostra o nascondi la barra laterale |
| `Ctrl+F` | Cerca |
| `Ctrl` + rotella, `Ctrl++` `Ctrl+-` | Zoom |
| `Ctrl+0` | Adatta alla larghezza |
| `Ctrl+O` | Apri |
| `Ctrl+S` / `Ctrl+Maiusc+S` | Salva / Salva con nome |
| `Ctrl+Z` / `Ctrl+Maiusc+Z` | Annulla / Ripeti |

## Limiti attuali

- Mancano stampa, compilazione dei moduli, firma digitale e riconoscimento del testo nelle scansioni (OCR)
- La modifica del testo lavora su una riga alla volta e usa caratteri standard, che possono differire dall'originale
- Il testo delle scansioni e quello ruotato non si possono modificare
- Una selezione non può estendersi su più pagine
- Un PDF firmato si salva solo come copia: la firma resta valida solo sull'originale

## Sviluppato con l'IA

**Il codice di PDF Reader è stato scritto interamente dall'intelligenza artificiale**, usando Claude (Anthropic) tramite Claude Code.

La scelta dello stack e delle funzionalità è invece frutto della collaborazione tra me e l'IA: io ho dato le richieste, deciso la direzione e provato l'app nell'uso reale; l'IA ha proposto le alternative, scritto il codice e i test.

Lo dichiaro per trasparenza: chi usa PDF Reader o vuole contribuire deve sapere com'è nato.

## Per chi sviluppa

| File | Contenuto |
|---|---|
| `src/pdf.rs` | Motore, senza interfaccia: apertura, testo, annotazioni, modifica, salvataggio |
| `src/window.rs` | Finestra, strumenti, navigazione |
| `src/page_view.rs` | Widget che disegna una pagina |
| `data/` | Stile, icone e voce di menu |

```bash
cargo test
```

## Licenza

[AGPL-3.0 o successiva](LICENSE), richiesta da MuPDF: puoi usare, modificare e ridistribuire PDF Reader, purché il codice resti aperto con la stessa licenza.
