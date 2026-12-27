//! Motore PDF: tutto ciò che legge o modifica il documento, senza dipendere da GTK.
use mupdf::color::AnnotationColor;
use mupdf::pdf::document::{Encryption, PdfWriteOptions};
use mupdf::pdf::{PdfAnnotation, PdfAnnotationType, PdfDocument, PdfPage};
use mupdf::pdf::annotation::{PdfRedactImageMethod, PdfRedactOptions};
use mupdf::text_page::{TextCharFlags, TextPageFlags};
use mupdf::link::LinkDestination;
use mupdf::{Colorspace, DestinationKind, DisplayList, Font, Matrix, Point, Quad, Rect};
use std::fmt::Write as _;
use std::io::Write as _;
use std::path::{Path, PathBuf};

pub type Res<T> = Result<T, String>;
/// Memoria massima per la cronologia di annulla/ripeti.
const HISTORY_LIMIT: usize = 256 << 20;

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

pub enum OpenError {
    Password,
    Other(String),
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Markup {
    Highlight,
    Underline,
    Strike,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Style {
    mono: bool,
    serif: bool,
    bold: bool,
    italic: bool,
    size: f32,
    argb: u32,
}

#[derive(Clone, Debug)]
pub struct Ch {
    pub c: char,
    pub quad: Quad,
    pub line: usize,
    origin: Point,
    style: Style,
    visible: bool,
}

pub struct Annot {
    pub index: usize,
    pub rect: Rect,
    pub contents: String,
    pub is_note: bool,
}

#[derive(Clone, PartialEq, Debug)]
pub enum Target {
    /// Pagina e altezza al suo interno.
    Page(usize, f32),
    Uri(String),
}

#[derive(Clone, PartialEq, Debug)]
pub struct Section {
    pub title: String,
    pub target: Option<Target>,
    pub children: Vec<Section>,
}

struct Snapshot {
    rev: u64,
    bytes: Vec<u8>,
}

pub struct Doc {
    pdf: PdfDocument,
    password: Option<String>,
    pub path: PathBuf,
    undo: Vec<Snapshot>,
    redo: Vec<Snapshot>,
    rev: u64,
    last_rev: u64,
    saved_rev: u64,
}

fn unlock(pdf: &mut PdfDocument, password: Option<&str>) -> Result<(), OpenError> {
    let other = |e| OpenError::Other(err(e));
    if pdf.needs_password().map_err(other)? {
        let ok = match password {
            Some(p) => pdf.authenticate(p).map_err(other)?,
            None => false,
        };
        if !ok {
            return Err(OpenError::Password);
        }
    }
    Ok(())
}

impl Doc {
    pub fn open(path: &Path, password: Option<String>) -> Result<Self, OpenError> {
        let bytes = std::fs::read(path).map_err(|e| OpenError::Other(err(e)))?;
        let mut pdf = PdfDocument::from_bytes(&bytes).map_err(|e| OpenError::Other(err(e)))?;
        unlock(&mut pdf, password.as_deref())?;
        Ok(Self {
            pdf,
            password,
            path: path.to_owned(),
            undo: vec![],
            redo: vec![],
            rev: 0,
            last_rev: 0,
            saved_rev: 0,
        })
    }

    pub fn page_count(&self) -> usize {
        self.pdf.page_count().unwrap_or(0).max(0) as usize
    }

    fn page(&self, i: usize) -> Res<PdfPage> {
        self.pdf.load_pdf_page(i as i32).map_err(err)
    }

    pub fn page_size(&self, i: usize) -> Res<(f32, f32)> {
        let b = self.page(i)?.bounds().map_err(err)?;
        Ok((b.width(), b.height()))
    }

    pub fn display_list(&self, i: usize) -> Res<DisplayList> {
        self.page(i)?.to_display_list(true).map_err(err)
    }

    /// Ogni risultato è l'elenco dei riquadri che copre, uno per riga.
    pub fn search(&self, i: usize, needle: &str) -> Res<Vec<Vec<Quad>>> {
        let fold = |c: char| if c.is_whitespace() { ' ' } else { c.to_lowercase().next().unwrap_or(c) };
        let needle: Vec<char> = needle.trim().chars().map(fold).collect();
        let chars = self.chars(i)?;
        // L'a capo vale come spazio, così si trovano anche le frasi spezzate su due righe.
        let mut hay: Vec<(char, usize)> = vec![];
        for (k, c) in chars.iter().enumerate() {
            let newline = k > 0 && chars[k - 1].line != c.line;
            for f in newline.then_some(' ').into_iter().chain([fold(c.c)]) {
                if f != ' ' || hay.last().is_some_and(|h| h.0 != ' ') {
                    hay.push((f, k));
                }
            }
        }
        let mut out = vec![];
        let mut k = 0;
        while !needle.is_empty() && k + needle.len() <= hay.len() {
            if hay[k..k + needle.len()].iter().map(|h| h.0).eq(needle.iter().copied()) {
                out.push(line_quads(&chars[hay[k].1..=hay[k + needle.len() - 1].1]));
                k += needle.len();
            } else {
                k += 1;
            }
        }
        Ok(out)
    }

    /// I caratteri della pagina in ordine di lettura.
    pub fn chars(&self, i: usize) -> Res<Vec<Ch>> {
        let page = self.page(i)?;
        let text = page.to_text_page(TextPageFlags::empty()).map_err(err)?;
        let mut lines = vec![];
        for block in text.blocks() {
            for line in block.lines() {
                let mut out = vec![];
                for ch in line.chars() {
                    let Some(c) = ch.char() else { continue };
                    let flags = ch.flags();
                    let font = ch.font();
                    let name = font.as_ref().map(|f| f.name().to_lowercase()).unwrap_or_default();
                    let has = |names: &[&str]| names.iter().any(|n| name.contains(n));
                    let sans = has(&["sans", "helvet", "arial", "calibri", "verdana", "cmss"]);
                    let f = font.as_ref();
                    out.push(Ch {
                        c,
                        quad: ch.quad(),
                        line: 0,
                        origin: ch.origin(),
                        visible: flags.intersects(TextCharFlags::FILLED | TextCharFlags::STROKED),
                        style: Style {
                            mono: f.is_some_and(|f| f.is_monospaced()) || has(&["courier", "mono", "cmtt"]),
                            serif: !sans
                                && (f.is_some_and(|f| f.is_serif())
                                    || has(&["times", "rom", "serif", "cmr", "garamond", "georgia", "cambria"])),
                            bold: flags.contains(TextCharFlags::BOLD) || f.is_some_and(|f| f.is_bold()),
                            italic: f.is_some_and(|f| f.is_italic()),
                            size: ch.size(),
                            argb: ch.argb(),
                        },
                    });
                }
                insert_line(&mut lines, out);
            }
        }
        for (n, line) in lines.iter_mut().enumerate() {
            line.iter_mut().for_each(|c| c.line = n);
        }
        Ok(lines.concat())
    }

    pub fn annots(&self, i: usize) -> Res<Vec<Annot>> {
        let page = self.page(i)?;
        let mut out = vec![];
        for (index, a) in page.annotations().enumerate() {
            let kind = a.r#type().map_err(err)?;
            if matches!(kind, PdfAnnotationType::Popup | PdfAnnotationType::Link) {
                continue;
            }
            out.push(Annot {
                index,
                rect: a.bounds().map_err(err)?,
                contents: a.contents().ok().flatten().unwrap_or_default().to_owned(),
                is_note: kind == PdfAnnotationType::Text,
            });
        }
        Ok(out)
    }

    pub fn links(&self, i: usize) -> Vec<(Rect, Target)> {
        let Ok(page) = self.page(i) else { return vec![] };
        // La libreria va in panico, invece di dare errore, se un link è danneggiato.
        let load = || page.links().map(|l| l.collect::<Vec<_>>());
        let links = std::panic::catch_unwind(std::panic::AssertUnwindSafe(load));
        let links = links.ok().and_then(Result::ok).unwrap_or_default();
        links.into_iter().filter_map(|l| Some((l.bounds, target(l.dest, Some(l.uri))?))).collect()
    }

    pub fn sections(&self) -> Vec<Section> {
        fn convert(items: Vec<mupdf::Outline>) -> Vec<Section> {
            let section = |o: mupdf::Outline| Section {
                title: o.title.split_whitespace().collect::<Vec<_>>().join(" "),
                target: target(o.dest, o.uri),
                children: convert(o.down),
            };
            items.into_iter().map(section).collect()
        }
        self.pdf.outlines().map(convert).unwrap_or_default()
    }

    /// Una firma digitale smette di essere valida se il file viene riscritto.
    pub fn is_signed(&self) -> bool {
        let flags = || {
            let form = self.pdf.catalog().ok()?.get_dict("AcroForm").ok()??;
            form.get_dict("SigFlags").ok()??.as_int().ok()
        };
        flags().unwrap_or(0) & 1 != 0
    }

    // ---- cronologia -------------------------------------------------------

    fn snapshot(&self) -> Res<Vec<u8>> {
        let mut bytes = vec![];
        let mut opts = PdfWriteOptions::default();
        opts.set_encryption(Encryption::Keep);
        self.pdf.write_to_with_options(&mut bytes, opts).map_err(err)?;
        Ok(bytes)
    }

    fn reopen(&self, bytes: &[u8]) -> Res<PdfDocument> {
        let mut pdf = PdfDocument::from_bytes(bytes).map_err(err)?;
        unlock(&mut pdf, self.password.as_deref()).map_err(|_| "Impossibile riaprire il documento".to_owned())?;
        Ok(pdf)
    }

    /// Esegue una modifica; se fallisce il documento torna com'era.
    fn edit<T>(&mut self, f: impl FnOnce(&mut PdfDocument) -> Res<T>) -> Res<T> {
        let bytes = self.snapshot()?;
        match f(&mut self.pdf) {
            Ok(v) => {
                self.undo.push(Snapshot { rev: self.rev, bytes });
                self.redo.clear();
                self.last_rev += 1;
                self.rev = self.last_rev;
                let mut total: usize = self.undo.iter().map(|s| s.bytes.len()).sum();
                while total > HISTORY_LIMIT && self.undo.len() > 1 {
                    total -= self.undo.remove(0).bytes.len();
                }
                Ok(v)
            }
            Err(e) => {
                self.pdf = self.reopen(&bytes)?;
                Err(e)
            }
        }
    }

    pub fn undo(&mut self) -> Res<bool> {
        self.travel(true)
    }

    pub fn redo(&mut self) -> Res<bool> {
        self.travel(false)
    }

    fn travel(&mut self, back: bool) -> Res<bool> {
        let from = if back { &self.undo } else { &self.redo };
        let Some(target) = from.last() else { return Ok(false) };
        let pdf = self.reopen(&target.bytes)?;
        let now = Snapshot { rev: self.rev, bytes: self.snapshot()? };
        let (from, to) = if back { (&mut self.undo, &mut self.redo) } else { (&mut self.redo, &mut self.undo) };
        self.rev = from.pop().map_or(self.rev, |s| s.rev);
        to.push(now);
        self.pdf = pdf;
        Ok(true)
    }

    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    pub fn is_dirty(&self) -> bool {
        self.rev != self.saved_rev
    }

    /// Scrive accanto all'originale e poi sostituisce: un errore a metà non rovina il file.
    pub fn save(&mut self, path: &Path) -> Res<()> {
        // La pulizia rinumera gli oggetti, quindi lavora su una copia. Serve a eliminare
        // davvero dal file il testo sostituito.
        let copy = self.reopen(&self.snapshot()?)?;
        let mut opts = PdfWriteOptions::default();
        opts.set_encryption(Encryption::Keep).set_garbage_level(4).set_compress(true);
        let mut bytes = vec![];
        copy.write_to_with_options(&mut bytes, opts).map_err(err)?;
        if self.reopen(&bytes)?.page_count().map_err(err)? as usize != self.page_count() {
            return Err("Il file generato non è valido: salvataggio annullato".into());
        }

        let target = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_owned());
        let name = target.file_name().ok_or("Nome del file non valido")?.to_string_lossy();
        let tmp = target.with_file_name(format!(".{name}.{}.tmp", std::process::id()));
        let write = || -> std::io::Result<()> {
            let mut f = std::fs::File::create_new(&tmp)?;
            if let Ok(meta) = std::fs::metadata(&target) {
                f.set_permissions(meta.permissions())?;
            }
            f.write_all(&bytes)?;
            f.sync_all()?;
            std::fs::rename(&tmp, &target)
        };
        if let Err(e) = write() {
            if e.kind() != std::io::ErrorKind::AlreadyExists {
                let _ = std::fs::remove_file(&tmp);
            }
            return Err(err(e));
        }
        self.path = path.to_owned();
        self.saved_rev = self.rev;
        Ok(())
    }

    // ---- annotazioni ------------------------------------------------------

    fn annotate(&mut self, i: usize, f: impl FnOnce(&mut PdfPage) -> Result<PdfAnnotation, mupdf::Error>) -> Res<()> {
        self.edit(|pdf| {
            let mut page = pdf.load_pdf_page(i as i32).map_err(err)?;
            let mut annot = f(&mut page).map_err(err)?;
            annot.update().map_err(err)?;
            page.update().map_err(err)?;
            Ok(())
        })
    }

    pub fn markup(&mut self, i: usize, kind: Markup, quads: Vec<Quad>, rgb: [f32; 3]) -> Res<()> {
        self.annotate(i, |page| {
            let mut a = match kind {
                Markup::Highlight => page.add_highlight_annotation(quads),
                Markup::Underline => page.add_underline_annotation(quads),
                Markup::Strike => page.add_strikeout_annotation(quads),
            }?;
            a.set_color(color(rgb))?;
            Ok(a)
        })
    }

    pub fn add_note(&mut self, i: usize, x: f32, y: f32, text: &str, rgb: [f32; 3]) -> Res<()> {
        self.annotate(i, |page| {
            let mut a = page.add_text_annotation(Rect::new(x, y, x + 20.0, y + 20.0), text)?;
            a.set_color(color(rgb))?;
            Ok(a)
        })
    }

    pub fn add_free_text(&mut self, i: usize, x: f32, y: f32, text: &str, size: f32) -> Res<()> {
        let font = Font::new("Helvetica").map_err(err)?;
        let width = |l: &str| l.chars().map(|c| advance(&font, c).unwrap_or(1.0) * size).sum::<f32>();
        let w = text.lines().map(width).fold(size, f32::max) + size;
        let h = text.lines().count().max(1) as f32 * size * 1.25 + size * 0.5;
        self.annotate(i, |page| {
            let mut a = page.add_free_text_annotation(Rect::new(x, y, x + w, y + h), text)?;
            a.set_default_appearance("Helv", size, Some(color([0.0; 3])))?;
            a.set_border_width(0.0)?;
            Ok(a)
        })
    }

    pub fn delete_annot(&mut self, i: usize, index: usize) -> Res<()> {
        self.edit(|pdf| {
            let mut page = pdf.load_pdf_page(i as i32).map_err(err)?;
            let a = page.annotations().nth(index).ok_or("Annotazione non trovata")?;
            page.delete_annotation(a).map_err(err)
        })
    }

    pub fn set_annot_text(&mut self, i: usize, index: usize, text: &str) -> Res<()> {
        self.annotate(i, |page| {
            let mut a = page
                .annotations()
                .nth(index)
                .ok_or_else(|| mupdf::Error::InvalidArgument("annotazione non trovata".into()))?;
            a.set_contents(text)?;
            Ok(a)
        })
    }

    // ---- pagine -----------------------------------------------------------

    pub fn rotate_page(&mut self, i: usize) -> Res<()> {
        self.edit(|pdf| {
            let mut page = pdf.load_pdf_page(i as i32).map_err(err)?;
            let r = page.rotation().map_err(err)?;
            page.set_rotation((r + 90).rem_euclid(360)).map_err(err)
        })
    }

    pub fn delete_page(&mut self, i: usize) -> Res<()> {
        if self.page_count() < 2 {
            return Err("Il documento deve avere almeno una pagina".into());
        }
        self.edit(|pdf| pdf.delete_page(i as i32).map_err(err))
    }

    pub fn move_page(&mut self, from: usize, to: usize) -> Res<()> {
        self.edit(|pdf| pdf.move_page(from, to).map_err(err))
    }

    // ---- testo esistente ----------------------------------------------------

    /// Sostituisce il testo di una riga, toccando solo la parte che cambia.
    pub fn edit_line(&mut self, i: usize, line: usize, new: &str) -> Res<()> {
        let all = self.chars(i)?;
        let mut old: Vec<&Ch> = all.iter().filter(|c| c.line == line).collect();
        while old.last().is_some_and(|c| c.c.is_whitespace()) {
            old.pop();
        }
        let new: Vec<char> = new.trim_end().chars().collect();
        let (Some(first), Some(last)) = (old.first(), old.last()) else {
            return Err("Riga non trovata".into());
        };
        if new.iter().any(|c| c.is_control()) {
            return Err("Il testo deve stare su una sola riga".into());
        }
        if (first.quad.ul.y - first.quad.ur.y).abs() > 0.1 || first.quad.ul.x > first.quad.ur.x {
            return Err("Il testo ruotato non si può modificare".into());
        }
        if !old.iter().all(|c| c.visible) {
            return Err("Questa pagina è una scansione: il testo fa parte dell'immagine".into());
        }
        if old.iter().map(|c| c.c).eq(new.iter().copied()) {
            return Ok(());
        }

        // Parte iniziale e finale invariate, arrotondate a parole intere.
        let same = |a: usize, b: usize| old[a].c == new[b];
        let min = old.len().min(new.len());
        let mut pre = (0..min).take_while(|&k| same(k, k)).count();
        if !((pre == old.len() || old[pre].c == ' ') && (pre == new.len() || new[pre] == ' ')) {
            while pre > 0 && old[pre - 1].c != ' ' {
                pre -= 1;
            }
        }
        let mut suf = (0..min - pre)
            .take_while(|&k| same(old.len() - 1 - k, new.len() - 1 - k))
            .count();
        while suf > 0 && old[old.len() - suf].c != ' ' {
            suf -= 1;
        }

        let inherit = old.get(pre).or(old.last()).unwrap_or(first);
        let base_y = inherit.origin.y;
        let x0 = old.get(pre).map_or(last.quad.ur.x, |c| c.quad.ul.x);
        let mid_old_w = match old.get(old.len() - suf) {
            Some(c) => c.quad.ul.x - x0,
            None => last.quad.ur.x - x0,
        };

        let mut fonts = Fonts::default();
        let mut glyphs = vec![];
        for (k, &c) in new.iter().enumerate().skip(pre) {
            // La coda, se va riscritta, conserva stile e apici originali.
            let src = if k >= new.len() - suf { old[old.len() - (new.len() - k)] } else { inherit };
            glyphs.push(fonts.glyph(c, src.style, src.origin.y - base_y)?);
        }
        let mid = new.len() - suf - pre;
        let mid_w: f32 = glyphs[..mid].iter().map(|g| g.advance).sum();
        let size = inherit.style.size;
        let mut old_end = old.len();
        if suf > 0 && (mid_w - mid_old_w).abs() < size * 0.3 {
            glyphs.truncate(mid);
            old_end -= suf;
        } else {
            let right = last.quad.ur.x;
            let page_w = self.page_size(i)?.0;
            let limit = all
                .iter()
                .filter(|c| c.line != line && !c.c.is_whitespace() && c.quad.ul.x > right)
                .filter(|c| (c.origin.y - base_y).abs() < size)
                .map(|c| c.quad.ul.x - size * 0.3)
                .fold(page_w - 12.0, f32::min);
            // Se altre righe finiscono allo stesso punto il testo è giustificato.
            let justified = all.iter().zip(all.iter().skip(1).map(Some).chain([None])).any(|(c, next)| {
                c.line != line && next.is_none_or(|n| n.line != c.line) && (c.quad.ur.x - right).abs() < 1.0
            });
            fit(&mut glyphs, x0, right, limit, justified)?;
        }

        let redact = old.get(pre..old_end).and_then(|cut| {
            let (a, b) = (cut.first()?, cut.last()?);
            Some(Rect::new(a.quad.ul.x + 0.05, base_y - size * 0.45, b.quad.ur.x - 0.05, base_y - size * 0.1))
        });
        self.edit(|pdf| {
            let mut page = pdf.load_pdf_page(i as i32).map_err(err)?;
            if let Some(rect) = redact {
                let a = page.add_redact_annotation(rect).map_err(err)?;
                let opts = PdfRedactOptions { image_method: PdfRedactImageMethod::None, ..Default::default() };
                // Solo questa: la pagina può avere altre censure non ancora applicate.
                a.apply_redaction_with_options(opts).map_err(err)?;
            }
            write_glyphs(pdf, &mut page, &fonts, &glyphs, x0, base_y)
        })
    }
}

/// MuPDF restituisce il testo nell'ordine in cui è scritto nel file, e le parti modificate
/// stanno in fondo: qui tornano nella loro riga, o prima della riga che hanno sotto.
fn insert_line(lines: &mut Vec<Vec<Ch>>, mut new: Vec<Ch>) {
    let ends = |l: &[Ch]| Some((l.first()?.quad.ul.x, l.last()?.quad.ur.x, l.first()?.origin.y, l.first()?.style.size));
    let mut at = None;
    while let Some((x0, x1, y, size)) = ends(&new) {
        let touching = lines.iter().position(|l| {
            ends(l).is_some_and(|(a, b, ly, _)| {
                let gap = (a - x1).max(x0 - b);
                (ly - y).abs() < 0.5 && gap < size * 0.5 && gap > -size * 0.5
            })
        });
        let Some(k) = touching else { break };
        new.extend(lines.remove(k));
        new.sort_by(|a, b| a.quad.ul.x.total_cmp(&b.quad.ul.x));
        // Lo spazio tra i due pezzi non è scritto nel file: va ricostruito.
        for k in (1..new.len()).rev() {
            let (a, b) = (&new[k - 1], &new[k]);
            if a.c != ' ' && b.c != ' ' && b.quad.ul.x - a.quad.ur.x > size * 0.15 {
                let mut gap = a.clone();
                gap.c = ' ';
                gap.quad = Quad::new(a.quad.ur, b.quad.ul, a.quad.lr, b.quad.ll);
                gap.origin.x = a.quad.ur.x;
                new.insert(k, gap);
            }
        }
        at = Some(at.map_or(k, |p: usize| p.min(k)));
    }
    let Some((x0, x1, y, size)) = ends(&new) else { return };
    let at = at.or_else(|| {
        lines.iter().position(|l| {
            ends(l).is_some_and(|(a, b, ly, _)| ly > y + size * 0.5 && b.min(x1) - a.max(x0) > 0.3 * (b - a).min(x1 - x0))
        })
    });
    lines.insert(at.unwrap_or(lines.len()), new);
}

fn target(dest: Option<LinkDestination>, uri: Option<String>) -> Option<Target> {
    let Some(d) = dest else {
        return uri.filter(|u| !u.is_empty() && !u.starts_with('#')).map(Target::Uri);
    };
    let top = match d.kind {
        DestinationKind::XYZ { top, .. } | DestinationKind::FitH { top } | DestinationKind::FitBH { top } => top,
        _ => None,
    };
    Some(Target::Page(d.loc.page_number as usize, top.unwrap_or(0.0).max(0.0)))
}

fn color([red, green, blue]: [f32; 3]) -> AnnotationColor {
    AnnotationColor::Rgb { red, green, blue }
}

fn advance(font: &Font, c: char) -> Option<f32> {
    match font.encode_character(c as i32) {
        Ok(g) if g > 0 => font.advance_glyph(g).ok(),
        _ => None,
    }
}

struct Glyph {
    font: usize,
    id: i32,
    advance: f32,
    dy: f32,
    size: f32,
    argb: u32,
    space: bool,
}

#[derive(Default)]
struct Fonts(Vec<(&'static str, Font)>);

impl Fonts {
    fn glyph(&mut self, c: char, s: Style, dy: f32) -> Res<Glyph> {
        // shortcut: usa i 12 font standard, non quello originale; per documenti con font
        // particolari servirà cercare l'equivalente tra quelli di sistema.
        let name = match (s.mono, s.serif, s.bold, s.italic) {
            (true, _, false, false) => "Courier",
            (true, _, true, false) => "Courier-Bold",
            (true, _, false, true) => "Courier-Oblique",
            (true, _, true, true) => "Courier-BoldOblique",
            (_, true, false, false) => "Times-Roman",
            (_, true, true, false) => "Times-Bold",
            (_, true, false, true) => "Times-Italic",
            (_, true, true, true) => "Times-BoldItalic",
            (_, _, false, false) => "Helvetica",
            (_, _, true, false) => "Helvetica-Bold",
            (_, _, false, true) => "Helvetica-Oblique",
            (_, _, true, true) => "Helvetica-BoldOblique",
        };
        let font = match self.0.iter().position(|f| f.0 == name) {
            Some(k) => k,
            None => {
                self.0.push((name, Font::new(name).map_err(err)?));
                self.0.len() - 1
            }
        };
        let f = &self.0[font].1;
        let id = f.encode_character(c as i32).unwrap_or(0);
        if id <= 0 {
            return Err(format!("Il simbolo «{c}» non è disponibile: questa parte della riga non si può riscrivere"));
        }
        let advance = f.advance_glyph(id).map_err(err)? * s.size;
        Ok(Glyph { font, id, advance, dy, size: s.size, argb: s.argb, space: c == ' ' })
    }
}

/// Regola gli spazi perché la riga resti giustificata e non superi `limit`.
fn fit(glyphs: &mut [Glyph], x0: f32, right: f32, limit: f32, justified: bool) -> Res<()> {
    let spaces: f32 = glyphs.iter().filter(|g| g.space).map(|g| g.advance).sum();
    let words: f32 = glyphs.iter().filter(|g| !g.space).map(|g| g.advance).sum();
    let ratio = |target: f32| (target - x0 - words) / spaces;
    let mut k = 1.0;
    if justified && spaces > 0.0 && (0.6..=1.8).contains(&ratio(right)) {
        k = ratio(right);
    } else if x0 + words + spaces > limit {
        if spaces == 0.0 || ratio(limit) < 0.6 {
            return Err("Il testo è troppo lungo per questa riga".into());
        }
        k = ratio(limit);
    }
    glyphs.iter_mut().filter(|g| g.space).for_each(|g| g.advance *= k);
    Ok(())
}

fn write_glyphs(pdf: &mut PdfDocument, page: &mut PdfPage, fonts: &Fonts, glyphs: &[Glyph], x0: f32, y: f32) -> Res<()> {
    if glyphs.is_empty() {
        return Ok(());
    }
    let inv = page.ctm().map_err(err)?.invert().ok_or("Pagina non valida")?;
    let mut res = page.resources().map_err(err)?;
    let mut dict = match res.get_dict("Font").map_err(err)? {
        Some(d) if d.is_dict().unwrap_or(false) => d,
        _ => {
            res.dict_put("Font", pdf.new_dict().map_err(err)?).map_err(err)?;
            res.get_dict("Font").map_err(err)?.ok_or("Risorse della pagina non valide")?
        }
    };
    let mut names = vec![];
    for (_, font) in &fonts.0 {
        let mut n = 0;
        while dict.get_dict(format!("PDFReader{n}").as_str()).map_err(err)?.is_some() {
            n += 1;
        }
        let name = format!("PDFReader{n}");
        dict.dict_put(name.as_str(), pdf.add_font(font).map_err(err)?).map_err(err)?;
        names.push(name);
    }

    let mut out = String::from("q BT\n");
    let mut x = x0;
    for g in glyphs {
        let mut m = Matrix::new(1.0, 0.0, 0.0, -1.0, x, y + g.dy);
        m.concat(inv.clone());
        let [r, gr, b] = [16, 8, 0].map(|s| (g.argb >> s & 255) as f32 / 255.0);
        let _ = writeln!(
            out,
            "/{} {} Tf {r} {gr} {b} rg {} {} {} {} {} {} Tm <{:04x}> Tj",
            names[g.font], g.size, m.a, m.b, m.c, m.d, m.e, m.f, g.id
        );
        x += g.advance;
    }
    out.push_str("ET Q\n");
    page.wrap_contents(pdf).map_err(err)?;
    page.insert_contents(pdf, out.as_bytes(), true).map_err(err)?;
    Ok(())
}

// ---- selezione ------------------------------------------------------------

/// Indice del carattere più vicino al punto.
pub fn nearest(chars: &[Ch], x: f32, y: f32) -> Option<usize> {
    let dist = |c: &Ch| {
        let gap = |v: f32, a: f32, b: f32| (a - v).max(v - b).max(0.0);
        gap(x, c.quad.ul.x, c.quad.ur.x) + 4.0 * gap(y, c.quad.ul.y, c.quad.ll.y)
    };
    (0..chars.len()).min_by(|&a, &b| dist(&chars[a]).total_cmp(&dist(&chars[b])))
}

/// Un riquadro per ogni riga dei caratteri dati.
pub fn line_quads(chars: &[Ch]) -> Vec<Quad> {
    chars
        .chunk_by(|a, b| a.line == b.line)
        .filter_map(|l| {
            let (a, b) = (&l.first()?.quad, &l.last()?.quad);
            Some(Quad::new(a.ul, b.ur, a.ll, b.lr))
        })
        .collect()
}

pub fn text_of(chars: &[Ch]) -> String {
    let lines = chars.chunk_by(|a, b| a.line == b.line);
    lines.map(|l| l.iter().map(|c| c.c).collect::<String>()).collect::<Vec<_>>().join("\n")
}

/// Pixel RGB della pagina; si può chiamare da un altro thread.
pub fn render(list: &DisplayList, scale: f32) -> Res<(i32, i32, usize, Vec<u8>)> {
    let pix = list.to_pixmap(&Matrix::new_scale(scale, scale), &Colorspace::device_rgb(), false).map_err(err)?;
    Ok((pix.width() as i32, pix.height() as i32, pix.stride() as usize, pix.samples().to_vec()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(name: &str) -> (Doc, PathBuf) {
        let path = std::env::temp_dir().join(format!("pdfreader-{}-{name}.pdf", std::process::id()));
        let mut pdf = PdfDocument::new();
        for _ in 0..2 {
            let mut page = pdf.new_page(mupdf::Size::A4).unwrap();
            let mut fonts = Fonts::default();
            let style = Style { mono: false, serif: true, bold: false, italic: false, size: 12.0, argb: 0xff000000 };
            for (n, line) in ["Il gatto dorme sul divano.", "Seconda riga intatta."].iter().enumerate() {
                let glyphs: Vec<_> = line.chars().map(|c| fonts.glyph(c, style, 0.0).unwrap()).collect();
                write_glyphs(&mut pdf, &mut page, &fonts, &glyphs, 72.0, 100.0 + 15.0 * n as f32).unwrap();
            }
        }
        pdf.save(path.to_str().unwrap()).unwrap();
        (open(&path), path)
    }

    fn open(path: &Path) -> Doc {
        Doc::open(path, None).unwrap_or_else(|_| panic!("apertura fallita"))
    }

    fn text(d: &Doc, i: usize) -> String {
        text_of(&d.chars(i).unwrap())
    }

    #[test]
    fn edit_save_undo() {
        let (mut d, path) = sample("edit");
        d.edit_line(0, 0, "Il cane nero dorme sul divano, è € 5.").unwrap();
        assert!(text(&d, 0).starts_with("Il cane nero dorme sul divano, è € 5.\nSeconda riga intatta."), "{}", text(&d, 0));
        assert!(text(&d, 1).starts_with("Il gatto"));
        assert_eq!(d.search(0, "5. SECONDA").unwrap()[0].len(), 2);
        // La stessa riga si può modificare di nuovo, anche solo nel mezzo.
        d.edit_line(0, 0, "Il cane bigio dorme sul divano, è € 5.").unwrap();
        assert_eq!(d.search(0, "cane bigio dorme").unwrap().len(), 1, "{}", text(&d, 0));
        assert!(d.undo().unwrap());
        assert!(d.is_dirty());
        d.save(&path).unwrap();
        assert!(!d.is_dirty());
        let saved = open(&path);
        assert!(text(&saved, 0).starts_with("Il cane nero") && !text(&saved, 0).contains("gatto"));
        assert!(d.undo().unwrap());
        assert!(d.is_dirty() && text(&d, 0).starts_with("Il gatto"));
        assert!(d.redo().unwrap());
        assert!(!d.is_dirty() && text(&d, 0).starts_with("Il cane"));
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn failed_edit_changes_nothing() {
        let (mut d, path) = sample("fail");
        assert!(d.edit_line(0, 0, "Il gatto 猫 dorme").is_err());
        assert!(d.edit_line(0, 0, &"parola ".repeat(60)).is_err());
        assert!(!d.is_dirty() && !d.can_undo() && text(&d, 0).contains("gatto dorme sul divano."));
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn annotations_and_pages() {
        let (mut d, path) = sample("annot");
        let chars = d.chars(0).unwrap();
        let sel = &chars[3..8];
        assert_eq!(text_of(sel), "gatto");
        for kind in [Markup::Highlight, Markup::Underline, Markup::Strike] {
            d.markup(0, kind, line_quads(sel), [1.0, 0.8, 0.0]).unwrap();
        }
        d.add_note(0, 200.0, 200.0, "nota", [1.0, 0.8, 0.0]).unwrap();
        d.add_free_text(0, 100.0, 300.0, "Perché €?\ndue", 14.0).unwrap();
        d.save(&path).unwrap();
        let mut d = open(&path);
        assert_eq!(d.annots(0).unwrap().len(), 5);
        let note = d.annots(0).unwrap().into_iter().find(|a| a.is_note).unwrap();
        d.set_annot_text(0, note.index, "cambiata").unwrap();
        assert!(d.annots(0).unwrap().iter().any(|a| a.contents == "cambiata"));
        d.delete_annot(0, note.index).unwrap();
        assert_eq!(d.annots(0).unwrap().len(), 4);

        let (w, h) = d.page_size(0).unwrap();
        d.rotate_page(0).unwrap();
        assert_eq!(d.page_size(0).unwrap(), (h, w));
        d.move_page(0, 1).unwrap();
        assert_eq!(d.annots(1).unwrap().len(), 4);
        d.edit_line(1, 0, "Il topo dorme sul divano.").unwrap_err();
        d.delete_page(0).unwrap();
        assert_eq!(d.page_count(), 1);
        assert!(d.delete_page(0).is_err());
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn links_and_sections() {
        use mupdf::pdf::PdfLink;
        let (mut d, path) = sample("links");
        let action = |s: &str| mupdf::pdf::LinkAction::Action(mupdf::pdf::PdfAction::Uri(s.into()));
        let mut page = d.pdf.load_pdf_page(0).unwrap();
        let link = PdfLink { bounds: Rect::new(70.0, 90.0, 200.0, 105.0), action: action("https://example.org/") };
        page.add_links(&mut d.pdf, &[link]).unwrap();
        let loc = mupdf::document::Location { chapter: 0, page_in_chapter: 1, page_number: 1 };
        let kind = DestinationKind::XYZ { left: None, top: Some(120.0), zoom: None };
        let child = mupdf::Outline {
            title: "Uno \n punto uno".into(),
            uri: None,
            dest: Some(LinkDestination { loc, kind }),
            down: vec![],
        };
        let toc = [mupdf::Outline { title: "Uno".into(), uri: None, dest: Some(LinkDestination { loc, kind }), down: vec![child] }];
        d.pdf.set_outlines(&toc).unwrap();
        d.save(&path).unwrap();
        let d = open(&path);
        assert!(matches!(&d.links(0)[..], [(_, Target::Uri(u))] if u == "https://example.org/"), "{:?}", d.links(0));
        let s = d.sections();
        assert_eq!(s[0].children[0].title, "Uno punto uno");
        let Some(Target::Page(1, y)) = s[0].children[0].target else { panic!("{s:?}") };
        assert!((y - 120.0).abs() < 1.0, "{y}");
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn encryption_is_kept() {
        let (d, path) = sample("enc");
        let mut opts = PdfWriteOptions::default();
        opts.set_encryption(Encryption::Aes256).set_user_password("segreta").set_owner_password("segreta");
        d.pdf.save_with_options(path.to_str().unwrap(), opts).unwrap();
        assert!(matches!(Doc::open(&path, None), Err(OpenError::Password)));
        let mut d = Doc::open(&path, Some("segreta".into())).unwrap_or_else(|_| panic!());
        d.edit_line(0, 0, "Il cane dorme sul divano.").unwrap();
        assert!(d.undo().unwrap() && d.redo().unwrap());
        d.save(&path).unwrap();
        assert!(matches!(Doc::open(&path, None), Err(OpenError::Password)));
        let d = Doc::open(&path, Some("segreta".into())).unwrap_or_else(|_| panic!());
        assert!(text(&d, 0).starts_with("Il cane"));
        std::fs::remove_file(path).unwrap();
    }

    /// Prova manuale: PDFREADER_PDF=copia.pdf PDFREADER_OUT=nuovo.pdf cargo test real_file -- --ignored --nocapture
    #[test]
    #[ignore]
    fn real_file() {
        let mut d = open(Path::new(&std::env::var("PDFREADER_PDF").unwrap()));
        let before = text(&d, 0);
        let find = |d: &Doc, s: &str| {
            let chars = d.chars(0).unwrap();
            let l = chars.chunk_by(|a, b| a.line == b.line).find(|l| text_of(l).contains(s)).unwrap();
            (l[0].line, text_of(l).trim_end().to_owned())
        };
        for (a, b) in [
            ("one night. ", "two long nights. "),
            ("reasonably", "fairly"),
            ("behavior is", "comportamento è, costa € 5,"),
            ("on the empty tape", "on tape"),
            ("Written test", "Prova scritta"),
        ] {
            let (line, t) = find(&d, a);
            let start = std::time::Instant::now();
            println!("{a:?}: {:?} in {:?}", d.edit_line(0, line, &t.replace(a, b)), start.elapsed());
        }
        let after = text(&d, 0);
        for (a, b) in before.lines().zip(after.lines()).filter(|(a, b)| a != b) {
            println!("- {a}\n+ {b}");
        }
        assert!(after.contains("steps on tape") && after.contains("with a fairly short"));
        let start = std::time::Instant::now();
        d.save(Path::new(&std::env::var("PDFREADER_OUT").unwrap())).unwrap();
        println!("salvataggio in {:?}", start.elapsed());
    }

    /// Tempi per pagina: PDFREADER_PDF=libro.pdf cargo test --release bench -- --ignored --nocapture
    #[test]
    #[ignore]
    fn bench() {
        use std::time::Instant;
        let path = std::env::var("PDFREADER_PDF").unwrap();
        let t = Instant::now();
        let d = open(Path::new(&path));
        let n = d.page_count();
        println!("apertura {:?}, {n} pagine", t.elapsed());
        let t = Instant::now();
        (0..n).for_each(|i| drop(d.page_size(i)));
        println!("dimensioni di tutte le pagine {:?}", t.elapsed());
        let stats = |name: &str, mut v: Vec<f64>| {
            v.sort_by(f64::total_cmp);
            println!("{name}: mediana {:.1} ms, 95% {:.1}, max {:.1}", v[v.len() / 2], v[v.len() * 95 / 100], v[v.len() - 1]);
        };
        let ms = |t: Instant| t.elapsed().as_secs_f64() * 1e3;
        let (mut lists, mut renders, mut texts) = (vec![], vec![], vec![]);
        for i in (0..n).step_by((n / 100).max(1)) {
            let t = Instant::now();
            let list = d.display_list(i).unwrap();
            lists.push(ms(t));
            let t = Instant::now();
            render(&list, 1.7).unwrap();
            renders.push(ms(t));
            let t = Instant::now();
            d.chars(i).unwrap();
            texts.push(ms(t));
        }
        stats("display list (thread interfaccia)", lists);
        stats("disegno (altro thread)", renders);
        stats("testo", texts);
        let t = Instant::now();
        let sections = d.sections();
        println!("indice: {} voci principali in {:?}", sections.len(), t.elapsed());
        // Il titolo deve trovarsi proprio dove porta la voce dell'indice.
        fn check(d: &Doc, s: &Section, found: &mut (usize, usize)) {
            if let Some(Target::Page(p, y)) = s.target {
                let words = s.title.split(' ').rev().take(2).collect::<Vec<_>>();
                let near = |w: &&str| {
                    d.search(p, w).unwrap().iter().flatten().any(|q| q.ll.y > y - 5.0 && q.ul.y < y + 130.0)
                };
                found.0 += usize::from(words.iter().any(near));
                found.1 += 1;
            }
            s.children.iter().for_each(|c| check(d, c, found));
        }
        let mut found = (0, 0);
        sections.iter().for_each(|s| check(&d, s, &mut found));
        println!("voci che portano al loro titolo: {} su {}", found.0, found.1);
        let links: Vec<_> = (0..n).flat_map(|i| d.links(i)).collect();
        let inside = links.iter().filter(|l| matches!(l.1, Target::Page(p, _) if p < n)).count();
        let web = links.iter().filter(|l| matches!(l.1, Target::Uri(_))).count();
        println!("link: {inside} interni, {web} esterni, {} in tutto", links.len());
    }
}
