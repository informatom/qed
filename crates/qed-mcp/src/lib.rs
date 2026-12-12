//! The MCP server (#105): lets an AI assistant (Claude Code, Claude
//! Desktop, …) work on one q.e.d. site through the Model Context Protocol.
//!
//! The assistant starts the app itself as `qed mcp /path/to/site`, and the
//! app calls [`serve`] instead of opening a window; the two talk over stdin
//! and stdout. It's a library and not a program of its own, so qed-core
//! is in the installers once, not twice. Like the app, it's a thin shell
//! around qed-core, with the app's rules: pages are checked before they're
//! written, a page that changed since the assistant read it isn't
//! overwritten, the open version is closed before deleting or moving, and
//! every change is recorded in the site's history like a save in the app.
//! It can build the site but not publish it; that stays a click in the app.
//!
//! stdout carries the protocol, so nothing else may be printed there;
//! messages for people go to stderr.

use std::path::{Path, PathBuf};

use qed_core::contributors::{EpisodePerson, Role};
use qed_core::media::{self, Library};
use qed_core::page::PageDate;
use qed_core::site::SiteError;
use qed_core::{editing, generator, history, shared, site, target};
use rmcp::handler::server::router::tool::ToolRouter;
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::{Implementation, ServerCapabilities, ServerConfig};
use rmcp::{ServerHandler, ServiceExt, schemars, tool, tool_handler, tool_router};
use serde::Deserialize;

/// The page format, the settings and the rules, so the assistant can
/// read and write pages without guessing; the `guide` tool returns it.
const GUIDE: &str = include_str!("guide.md");

/// What the assistant is told when it connects. Assistants shorten long
/// instructions (Claude Code cut the whole guide off after about 2 KB),
/// so this only says what the server is and to read the guide first.
const INSTRUCTIONS: &str = "This server works on one website made with q.e.d., a desktop app for \
websites and podcast sites. The site's owner edits it in the app, without programming; you edit \
the same files through these tools, and every change is recorded in the site's history, where the \
owner can undo it. Before changing anything, call the guide tool once: it explains the page \
format, the blocks, the footer, the site settings, links and files, icons and how to work well \
with the owner. Publishing is the owner's decision, made in the app.";

/// A tool's answer: text for the assistant, or what went wrong, which the
/// assistant sees as a failed tool call it can react to.
type Reply = Result<String, String>;

#[derive(Clone)]
struct Qed {
    /// The site folder; nothing outside it is touched.
    root: PathBuf,
    tool_router: ToolRouter<Self>,
}

#[derive(Deserialize, schemars::JsonSchema)]
struct PageFile {
    /// The page file, relative to the site folder, as `list_pages` shows
    /// it: `pages/about.md`, `pages/blog/2026-10-29-news.md`; for
    /// read_page also `footer.md`, `episode.md` or `shared/teaser.md`.
    file: String,
}

#[derive(Deserialize, schemars::JsonSchema)]
struct WritePage {
    /// The page file, as `list_pages` shows it, or `footer.md`,
    /// `footer.en.md`, `episode.md`, `shared/teaser.md`.
    file: String,
    /// The page's whole new text: settings between `+++` lines, then
    /// Markdown and `:::` blocks.
    text: String,
    /// The stamp `read_page` gave with the text this change is based on.
    stamp: String,
}

#[derive(Deserialize, schemars::JsonSchema)]
struct DeleteFile {
    /// The file's name as list_files shows it: `team.jpg`, `logos/a.png`;
    /// in static also a folder.
    name: String,
    /// `media` (images, the default), `assets`, `static`, `audio` or
    /// `transcripts`.
    library: Option<String>,
}

#[derive(Deserialize, schemars::JsonSchema)]
struct FindIcons {
    /// Words for what the icon should show: `mail`, `envelope`, `heart
    /// filled`, `mastodon`.
    query: String,
}

#[derive(Deserialize, schemars::JsonSchema)]
struct WriteSettings {
    /// The whole new text of `site.toml`.
    text: String,
    /// The stamp `read_settings` gave with the text this change is based on.
    stamp: String,
}

#[derive(Deserialize, schemars::JsonSchema)]
struct CreatePage {
    /// The address of the page it goes below: `` for the top level,
    /// `blog` for a post in the blog.
    parent: String,
    title: String,
    /// `YYYY-MM-DD` makes it a post (or an episode below `episodes`); with
    /// a time, `YYYY-MM-DDTHH:MM:SS`, posts of one day keep their order in
    /// feeds. Without a time, none is written.
    date: Option<String>,
    /// The last part of its address, to keep a name it had elsewhere:
    /// `2016-10-02-beginn`. Left out, it comes from the title, with the
    /// date first for a post.
    slug: Option<String>,
}

#[derive(Deserialize, schemars::JsonSchema)]
struct Translation {
    /// The page in the main language, as `list_pages` shows it:
    /// `pages/about.md`, `pages/index.md` for the start page; or a shared
    /// block, `shared/teaser.md`.
    file: String,
    /// The further language's code, as in `[languages.en]`: `en`.
    language: String,
}

#[derive(Deserialize, schemars::JsonSchema)]
struct MovePage {
    /// The page file, as `list_pages` shows it.
    file: String,
    /// The address of its new parent page: `` for the top level.
    parent: String,
    /// The last part of its new address: `team` for `/about/team`.
    slug: String,
}

#[derive(Deserialize, schemars::JsonSchema)]
struct Files {
    /// `media` (images, the default), `assets` (files to download),
    /// `static` (files the website gets as they are), and on podcast sites
    /// `audio` (episode audio) or `transcripts` (WebVTT files).
    library: Option<String>,
}

#[derive(Deserialize, schemars::JsonSchema)]
struct Import {
    /// The full path of a file on this computer to copy into the site; for
    /// `static`, also a folder, copied with everything in it.
    path: String,
    /// `media` (images, the default), `assets` (files to download),
    /// `static` (files the website gets as they are, at the same address),
    /// and on podcast sites `audio` (MP3, M4A, Ogg, Opus, FLAC) or
    /// `transcripts` (WebVTT `.vtt`).
    library: Option<String>,
    /// Only for `static`: the folder in it to copy into, `pdf` or
    /// `talks/2019`; the top of `static/` if left out.
    folder: Option<String>,
}

#[derive(Deserialize, schemars::JsonSchema)]
struct Versions {
    /// Only the versions that changed this file (`pages/about.md`); all
    /// versions of the site if left out.
    file: Option<String>,
}

#[derive(Deserialize, schemars::JsonSchema)]
struct CreateEpisode {
    title: String,
    /// The episode's number; the one after the highest if left out.
    number: Option<u32>,
    /// `YYYY-MM-DD` (or `YYYY-MM-DDTHH:MM:SS`), for an episode carried
    /// over from an old site; now if left out.
    date: Option<String>,
    /// The last part of its address, to keep the name it had elsewhere:
    /// `2016-03-22-episode0`. Left out, it comes from the date and title.
    slug: Option<String>,
    /// A short teaser lists and feeds show, such as the old subtitle.
    summary: Option<String>,
    /// Old addresses that should lead to the episode:
    /// `/2016/03/22/episode0.html`.
    redirect_from: Option<Vec<String>>,
    /// The guid the old feed gave the episode, so apps don't show it
    /// again as new. A new one if left out.
    guid: Option<String>,
    /// Who's in it; the podcast's team if left out. Save the contributors
    /// first.
    people: Option<Vec<PersonInput>>,
    /// The episode's audio files, already imported with import_file
    /// (library audio), one per format: `episode0.mp3`. Their format,
    /// size and the duration are read from them.
    audio: Option<Vec<String>>,
}

#[derive(Deserialize, schemars::JsonSchema)]
struct PersonInput {
    /// The contributor's id, as list_contributors shows it.
    contributor: String,
    /// `host` (if left out), `co-host`, `guest-host`, `guest`, `narrator`,
    /// `producer`, `audio-editor`, `sound-designer`, `composer`,
    /// `transcriber` or `cover-art-designer`.
    role: Option<String>,
}

#[derive(Deserialize, schemars::JsonSchema)]
struct AudioName {
    /// The file's name in the site's audio, as import_file returned it or
    /// list_files (library audio) shows it: `episode1.mp3`.
    name: String,
}

#[derive(Deserialize, schemars::JsonSchema)]
struct ContributorLinkInput {
    /// The link text, `Website` or `Mastodon`; the address if left out.
    title: Option<String>,
    url: String,
}

#[derive(Deserialize, schemars::JsonSchema)]
struct SaveContributor {
    /// The contributor's id (their file name in `contributors/`, which
    /// episodes refer to) to change them; left out for a new one, whose id
    /// comes from the name: `Stefan Haslinger` is `stefan-haslinger`.
    id: Option<String>,
    name: String,
    /// A picture in the site's images (media), best square.
    photo: Option<String>,
    /// Their website, Mastodon profile and so on.
    links: Option<Vec<ContributorLinkInput>>,
    /// About them, in Markdown.
    bio: Option<String>,
}

#[derive(Deserialize, schemars::JsonSchema)]
struct ContributorId {
    /// The contributor's id, as list_contributors shows it.
    id: String,
}

#[derive(Deserialize, schemars::JsonSchema)]
struct Note {
    /// What changed, in a few words, as the site owner would say it.
    note: String,
}

#[tool_router]
impl Qed {
    fn new(root: PathBuf) -> Self {
        Qed {
            root,
            tool_router: Self::tool_router(),
        }
    }

    #[tool(
        description = "How q.e.d. sites work: the page format and all page settings, every block type, the footer and shared blocks, the site settings (site.toml), links and files, themes and icons, and how to work well with the site's owner. Read it once before changing anything."
    )]
    async fn guide(&self) -> Reply {
        Ok(full_guide())
    }

    #[tool(
        description = "The site's title, language and further languages, theme, web address, whether it's a podcast, how many pages it has (posts included, and how many of them are posts), and what changed since the last version."
    )]
    async fn site_info(&self) -> Reply {
        let site = site::open(&self.root).map_err(text)?;
        let config = &site.config;
        let status = history::status(&self.root).map_err(text)?;
        let mut out = format!(
            "Title: {}\nLanguage: {}\nTheme: {}\nWeb address: {}\nPodcast: {}\nPages: {} ({} of them posts)\nShared blocks: {}\nFooter: {}\n",
            config.title,
            config.language,
            config.theme,
            config.base_url.as_deref().unwrap_or("(none yet)"),
            if config.podcast.is_some() {
                "yes"
            } else {
                "no"
            },
            site.pages.len(),
            posts(&site),
            site.shared.len(),
            if site.footer.is_some() {
                "footer.md"
            } else {
                "none"
            },
        );
        if config.podcast.is_some() {
            out.push_str(&format!(
                "Episodes: {} · Contributors: {}\n",
                qed_core::podcast::episodes(&site).count(),
                site.contributors.len()
            ));
        }
        if !config.languages.is_empty() {
            let codes: Vec<&str> = config.languages.keys().map(String::as_str).collect();
            out.push_str(&format!(
                "Further languages: {} (create_translation makes a page's translation)\n",
                codes.join(", ")
            ));
        }
        if !status.tracked {
            out.push_str("History: none; changes aren't recorded as versions.\n");
        } else if status.open || !status.changes.is_empty() {
            out.push_str("History: saves since the last version are kept in the open version.\n");
        }
        Ok(out)
    }

    #[tool(
        description = "Every page with its address, file, title and date (a page with a date is a post), first how many pages and posts there are; drafts and menus marked. Use the file with read_page, write_page, move_page and delete_page. At the end the footer, episode layout and shared blocks, for read_page and write_page."
    )]
    async fn list_pages(&self) -> Reply {
        let site = site::open(&self.root).map_err(text)?;
        let mut out = format!(
            "{} pages, {} of them posts.\n\n",
            site.pages.len(),
            posts(&site)
        );
        for page in &site.pages {
            let front = &page.content.front;
            let mut marks = Vec::new();
            if let Some(date) = &front.date {
                marks.push(date.to_string());
            }
            if front.draft {
                marks.push("draft".to_string());
            }
            if front.menu != qed_core::page::Menu::None {
                marks.push(format!("{:?} menu", front.menu).to_lowercase());
            }
            let marks = if marks.is_empty() {
                String::new()
            } else {
                format!(" ({})", marks.join(", "))
            };
            out.push_str(&format!(
                "/{} · {} · {}{marks}\n",
                page.path,
                page.file.display(),
                front.title
            ));
        }
        let mut parts: Vec<String> = site
            .footer
            .iter()
            .chain(&site.footer_translations)
            .map(|footer| format!("{} · the footer", footer.file.display()))
            .collect();
        if let Some(layout) = &site.episode_layout {
            parts.push(format!("{} · the episode layout", layout.file.display()));
        }
        parts.extend(site.shared.iter().map(|piece| {
            let name = shared::name_of(piece);
            match shared::split_name(name) {
                (base, Some(code)) => format!(
                    "{} · shared block \"{}\", {code} translation of {base}",
                    piece.file.display(),
                    piece.content.front.title
                ),
                _ => format!(
                    "{} · shared block \"{}\"",
                    piece.file.display(),
                    piece.content.front.title
                ),
            }
        }));
        if parts.is_empty() {
            out.push_str("\nNo footer or shared blocks yet (footer.md, shared/<name>.md).\n");
        } else {
            out.push_str(&format!("\nNot pages:\n{}\n", parts.join("\n")));
        }
        Ok(out)
    }

    #[tool(
        description = "A page file's whole text (settings between +++ lines, then Markdown and ::: blocks) and its stamp. Pass the stamp to write_page, so a change made meanwhile in the app isn't overwritten. Also reads the footer (footer.md, footer.en.md for a language), the episode layout (episode.md) and shared blocks (shared/teaser.md); one that doesn't exist yet reads as empty text."
    )]
    async fn read_page(&self, Parameters(PageFile { file }): Parameters<PageFile>) -> Reply {
        let (content, stamp) = editing::page_text(&self.root, Path::new(&file)).map_err(text)?;
        Ok(format!("stamp: {stamp}\n\n{content}"))
    }

    #[tool(
        description = "Replaces a page file's whole text, read with read_page. It must be a valid page with a title; mistakes come back with their line. Refused if the file changed since that read: read it again then. Recorded in the site's history. Also writes the footer, the episode layout and shared blocks (a new shared block is made by writing it; its name is lowercase letters, digits and dashes; `shared/teaser.en.md` is its translation, start it with create_translation); for those, empty text removes the file."
    )]
    async fn write_page(
        &self,
        Parameters(WritePage {
            file,
            text: content,
            stamp,
        }): Parameters<WritePage>,
    ) -> Reply {
        if editing::is_part(Path::new(&file)) {
            editing::write_part_text(&self.root, Path::new(&file), &content, &stamp)
                .map_err(text)?;
            self.record()?;
            let (_, stamp) = editing::page_text(&self.root, Path::new(&file)).map_err(text)?;
            let notes = qed_core::page::parse(&content)
                .map(|parsed| editing::icon_notes(&self.root, &parsed, &content))
                .unwrap_or_default();
            return Ok(with_notes(
                format!("Saved {file}. New stamp: {stamp}"),
                &notes,
            ));
        }
        let page = editing::write_page_text(&self.root, Path::new(&file), &content, &stamp)
            .map_err(text)?;
        self.record()?;
        let (_, stamp) = editing::page_text(&self.root, &page.file).map_err(text)?;
        let notes = editing::icon_notes(&self.root, &page.content, &content);
        let blocks = match page.content.blocks.len() {
            1 => "1 block".to_string(),
            count => format!("{count} blocks"),
        };
        Ok(with_notes(
            format!("Saved /{} ({blocks}). New stamp: {stamp}", page.path),
            &notes,
        ))
    }

    #[tool(
        description = "Makes a new page below a parent page, with a title and, for a post, a date. The last part of its address (and its file name) comes from the title, with the date first for a post, unless slug gives it. Returns the new page's file, text and stamp, to fill in with write_page."
    )]
    async fn create_page(
        &self,
        Parameters(CreatePage {
            parent,
            title,
            date,
            slug,
        }): Parameters<CreatePage>,
    ) -> Reply {
        let date = date
            .as_deref()
            .map(|date| {
                PageDate::parse(date).ok_or(format!(
                    "\"{date}\" isn't a date like 2026-10-29 or 2026-10-29T14:30:00"
                ))
            })
            .transpose()?;
        let page = site::create_page_named(&self.root, &parent, &title, slug.as_deref(), date)
            .map_err(text)?;
        self.record()?;
        let (content, stamp) = editing::page_text(&self.root, &page.file).map_err(text)?;
        Ok(format!(
            "Made /{} in {}.\nstamp: {stamp}\n\n{content}",
            page.path,
            page.file.display()
        ))
    }

    #[tool(
        description = "Makes a page's translation into one of the site's further languages (`[languages.en]` in site.toml; add the language with write_settings first): `pages/about.en.md` beside `pages/about.md`, at /en/about. It starts as a draft copy of the page; translate it with write_page and take out `draft = true` when it's done, or it isn't on the website. A shared block (`shared/teaser.md`) gets its translation the same way (`shared/teaser.en.md`), but not as a draft: English pages show it at once. Returns the new file, text and stamp."
    )]
    async fn create_translation(
        &self,
        Parameters(Translation { file, language }): Parameters<Translation>,
    ) -> Reply {
        let site = site::open(&self.root).map_err(text)?;
        let page =
            site::create_translation(&site, Path::new(&file), language.trim()).map_err(text)?;
        self.record()?;
        let (content, stamp) = editing::page_text(&self.root, &page.file).map_err(text)?;
        let made = if page.file.starts_with(shared::SHARED_DIR) {
            format!(
                "Made {}, a copy to translate; {} pages show it already.",
                page.file.display(),
                page.language.as_deref().unwrap_or_default()
            )
        } else {
            format!("Made /{} in {} (a draft).", page.path, page.file.display())
        };
        Ok(format!("{made}\nstamp: {stamp}\n\n{content}"))
    }

    #[tool(
        description = "Gives a page a new address: another parent, a new last part, or both. Links to it in other pages are rewritten and its old address is kept as a redirect. The version before the move stays in the history."
    )]
    async fn move_page(
        &self,
        Parameters(MovePage { file, parent, slug }): Parameters<MovePage>,
    ) -> Reply {
        let page =
            editing::move_page(&self.root, Path::new(&file), &parent, &slug).map_err(text)?;
        self.record()?;
        Ok(format!(
            "Moved to /{} ({}).",
            page.path,
            page.file.display()
        ))
    }

    #[tool(
        description = "Deletes a page, unless other pages link to it (they're listed then) or it's the start page or has pages below it. It can be brought back from the history in the app."
    )]
    async fn delete_page(&self, Parameters(PageFile { file }): Parameters<PageFile>) -> Reply {
        let site = site::open(&self.root).map_err(text)?;
        let page = site
            .pages
            .iter()
            .find(|page| page.file == Path::new(&file))
            .ok_or(format!("{file} isn't a page of this site"))?;
        let linking = site::pages_linking_to(&site, &page.path);
        if !linking.is_empty() {
            return Err(format!(
                "Not deleted: /{} is linked from {}. Change those links first.",
                page.path,
                linking.join(", ")
            ));
        }
        editing::delete_page(&self.root, Path::new(&file)).map_err(text)?;
        self.record()?;
        Ok(format!("Deleted /{}.", page.path))
    }

    #[tool(
        description = "Finds icon names for `:icon-name:` in text and `icon` in page settings, best first (at most 40): by name and by what the icon shows, so envelope finds mail. Every word must match."
    )]
    async fn find_icons(&self, Parameters(FindIcons { query }): Parameters<FindIcons>) -> Reply {
        let names = qed_core::icons::search(&query, 40);
        if names.is_empty() {
            return Ok(format!("No icon for \"{query}\". Try another word."));
        }
        Ok(names.join(", "))
    }

    #[tool(
        description = "The site's settings, site.toml, as text with its stamp: title, language, logo, theme, web address, menu, footer colors, profiles and more (the guide tool lists them). Pass the stamp to write_settings."
    )]
    async fn read_settings(&self) -> Reply {
        let (content, stamp) = editing::settings_text(&self.root).map_err(text)?;
        Ok(format!("stamp: {stamp}\n\n{content}"))
    }

    #[tool(
        description = "Replaces site.toml's whole text, read with read_settings. Refused if it isn't valid or the site wouldn't open with it (the reason comes back), or if it changed since that read. Keep what you don't change as it is, comments included. Recorded in the site's history."
    )]
    async fn write_settings(
        &self,
        Parameters(WriteSettings {
            text: content,
            stamp,
        }): Parameters<WriteSettings>,
    ) -> Reply {
        editing::write_settings_text(&self.root, &content, &stamp).map_err(text)?;
        self.record()?;
        let (_, stamp) = editing::settings_text(&self.root).map_err(text)?;
        Ok(format!("Saved site.toml. New stamp: {stamp}"))
    }

    #[tool(
        description = "The site's images (library media), files to download (library assets), files the website gets as they are (library static), or on a podcast site its episode audio (library audio) and transcripts (library transcripts): name, size, image size, and which pages use each. Images are used in blocks by name (image = \"team.jpg\") and in text as /media/team.jpg; static/pdf/talk.pdf is at /pdf/talk.pdf."
    )]
    async fn list_files(&self, Parameters(Files { library }): Parameters<Files>) -> Reply {
        let library = parse_library(library.as_deref())?;
        let site = site::open(&self.root).map_err(text)?;
        let files = media::list(&site, library).map_err(text)?;
        if files.is_empty() {
            return Ok("No files yet.".to_string());
        }
        let mut out = String::new();
        for file in files {
            let size = match (file.width, file.height) {
                (Some(width), Some(height)) => format!(", {width}×{height} px"),
                _ => String::new(),
            };
            // Files set in the site's settings are in use without any page.
            let settings: Vec<&str> = [
                (file.site_logo, "the site's logo"),
                (file.site_icon, "the site's icon"),
                (file.podcast_cover, "the podcast's cover"),
            ]
            .into_iter()
            .filter_map(|(set, what)| set.then_some(what))
            .collect();
            let used = if file.used_by.is_empty() && settings.is_empty() {
                "unused".to_string()
            } else {
                // Pages as addresses; the footer and the like as they are.
                let pages: Vec<String> = file
                    .used_by
                    .iter()
                    .map(|path| match path.starts_with('(') {
                        true => path.clone(),
                        false => format!("/{path}"),
                    })
                    .collect();
                let all: Vec<String> = settings
                    .iter()
                    .map(|what| what.to_string())
                    .chain(pages)
                    .collect();
                format!("in use: {}", all.join(", "))
            };
            out.push_str(&format!(
                "{} · {} KB{size} · {used}\n",
                file.name,
                file.size / 1024
            ));
        }
        Ok(out)
    }

    #[tool(
        description = "Copies a file from this computer into the site's images (media), downloads (assets), episode audio (audio) or transcripts (transcripts), with a clean name, which it returns: episodes refer to audio and transcripts by that name. Into static, a file or a whole folder keeps its name and goes into the given folder, so the website has it at the same address as before: folder pdf puts 33C3.pdf at /pdf/33C3.pdf. Static files are for what must stay as it is, such as old slide shows or verification files; images belong in media."
    )]
    async fn import_file(
        &self,
        Parameters(Import {
            path,
            library,
            folder,
        }): Parameters<Import>,
    ) -> Reply {
        let library = parse_library(library.as_deref())?;
        let source = Path::new(&path);
        let name = match (library, folder) {
            (Library::Static, folder) => {
                media::import_static(&self.root, folder.as_deref().unwrap_or(""), source)
            }
            (_, Some(_)) => return Err("a folder can only be given for static".to_string()),
            (library, None) => media::import(&self.root, library, source),
        }
        .map_err(text)?;
        self.record()?;
        Ok(format!("Imported as {name}."))
    }

    #[tool(
        description = "Deletes a file from the site's images (media), downloads (assets) or static files, in static also a whole folder. Refused while a page, the footer or the site's settings still use it (logo, site icon, podcast cover): change those first. To replace an image, import the new one, point the pages to it, then delete the old one. Recorded in the site's history, so the owner can bring it back."
    )]
    async fn delete_file(
        &self,
        Parameters(DeleteFile { name, library }): Parameters<DeleteFile>,
    ) -> Reply {
        let library = parse_library(library.as_deref())?;
        let site = site::open(&self.root).map_err(text)?;
        media::delete(&site, library, &name).map_err(text)?;
        self.record()?;
        Ok(format!("Deleted {name}."))
    }

    #[tool(
        description = "Builds the website into the site's _site folder, as the app's Build does, and reports what it made and any notes, such as links to pages that don't exist. Doesn't publish."
    )]
    async fn build_site(&self) -> Reply {
        let root = self.root.clone();
        // Building takes a while and blocks; keep it off the threads that
        // answer the assistant.
        let report = tokio::task::spawn_blocking(move || {
            let site = site::open(&root).map_err(text)?;
            generator::build(&site).map_err(text)
        })
        .await
        .map_err(text)??;
        let mut out = format!(
            "Built {} pages into {} ({} drafts left out, {} resized images).\n",
            report.pages,
            report.out_dir.display(),
            report.drafts_skipped,
            report.resized_images
        );
        for note in &report.notes {
            out.push_str(&format!("Note: {note}\n"));
        }
        Ok(out)
    }

    #[tool(
        description = "Makes the site a podcast site, as the app's Podcast tab does: `[podcast]` in site.toml (MP3, audio kept out of the history), and the latest episode and the Subscribe button on the start page if it has neither. Then fill `[podcast]` with write_settings (the guide's Podcasts part lists its settings) and make episodes with create_episode."
    )]
    async fn start_podcast(&self) -> Reply {
        qed_core::podcast::start_podcast(&self.root).map_err(text)?;
        let site = site::open(&self.root).map_err(text)?;
        qed_core::podcast::sync_audio_ignore(&self.root, site.config.podcast.as_ref())
            .map_err(text)?;
        self.record()?;
        Ok("The site is a podcast site now. Its feed will be /episodes.mp3.rss.".to_string())
    }

    #[tool(
        description = "Makes a new podcast episode below /episodes (the first one also makes the /episodes page, which lists them), with a number, a guid of its own and the podcast's team as its people. For an episode carried over from an old site, give its date, old name (slug), summary, old addresses, old guid, people and audio files (imported first) here, all in this one call. Returns the new page's file, text and stamp: add the show notes and chapters to that text and write it with write_page."
    )]
    async fn create_episode(
        &self,
        Parameters(CreateEpisode {
            title,
            number,
            date,
            slug,
            summary,
            redirect_from,
            guid,
            people,
            audio,
        }): Parameters<CreateEpisode>,
    ) -> Reply {
        let date = match date.as_deref() {
            Some(date) => Some(PageDate::parse(date).ok_or(format!(
                "\"{date}\" isn't a date like 2026-10-29 or 2026-10-29T14:30:00"
            ))?),
            None => PageDate::now(),
        };
        let people = people
            .map(|people| {
                people
                    .into_iter()
                    .map(|person| {
                        let role = match person.role.as_deref() {
                            None => Role::default(),
                            Some(name) => Role::from_name(name)
                                .ok_or(format!("\"{name}\" isn't one of the roles"))?,
                        };
                        Ok(EpisodePerson {
                            contributor: person.contributor,
                            role,
                        })
                    })
                    .collect::<Result<Vec<_>, String>>()
            })
            .transpose()?;
        let details = qed_core::podcast::NewEpisode {
            summary,
            redirect_from: redirect_from.unwrap_or_default(),
            guid,
            people,
            audio: audio.unwrap_or_default(),
        };
        let page = qed_core::podcast::create_episode_at(
            &self.root,
            &title,
            number,
            date,
            slug.as_deref(),
            details,
        )
        .map_err(text)?;
        self.record()?;
        let (content, stamp) = editing::page_text(&self.root, &page.file).map_err(text)?;
        Ok(format!(
            "Made /{} in {}.\nstamp: {stamp}\n\n{content}",
            page.path,
            page.file.display()
        ))
    }

    #[tool(
        description = "An audio file's format, size in bytes and length, read from the file in the site's audio, for an episode's `[[episode.audio]]` (`format`, `file`, `length`) and its `duration`."
    )]
    async fn audio_info(&self, Parameters(AudioName { name }): Parameters<AudioName>) -> Reply {
        let path = media::path_of(&self.root, Library::Audio, &name).map_err(text)?;
        let info = qed_core::podcast::audio_info(&path)?;
        Ok(format!(
            "format = \"{}\"\nfile = \"{name}\"\nlength = {}\nduration = \"{}\"",
            info.format.extension(),
            info.length,
            info.duration
        ))
    }

    #[tool(
        description = "The podcast's contributors (hosts, guests and others in its episodes): id, name, photo, links, and where they're listed. Episodes and the podcast's team refer to them by id (`contributor = \"stefan-haslinger\"`)."
    )]
    async fn list_contributors(&self) -> Reply {
        let site = site::open(&self.root).map_err(text)?;
        if site.contributors.is_empty() {
            return Ok("No contributors yet; save_contributor makes one.".to_string());
        }
        let mut out = String::new();
        for contributor in &site.contributors {
            let links: Vec<String> = contributor
                .links
                .iter()
                .map(|link| match &link.title {
                    Some(title) => format!("{title} <{}>", link.url),
                    None => link.url.clone(),
                })
                .collect();
            let listed = qed_core::contributors::episodes_with(&site, &contributor.id);
            out.push_str(&format!(
                "{} · {}{}{} · {}\n",
                contributor.id,
                contributor.name,
                contributor
                    .photo
                    .as_deref()
                    .map(|photo| format!(" · photo {photo}"))
                    .unwrap_or_default(),
                if links.is_empty() {
                    String::new()
                } else {
                    format!(" · {}", links.join(", "))
                },
                if listed.is_empty() {
                    "in no episode".to_string()
                } else {
                    format!("in {}", listed.join(", "))
                }
            ));
        }
        Ok(out)
    }

    #[tool(
        description = "Saves a contributor: a new one without id (the id comes from the name and is returned), or changes the one with that id, whose id stays when the name changes. Everything is replaced by what's given, so pass the links and bio they should keep."
    )]
    async fn save_contributor(
        &self,
        Parameters(SaveContributor {
            id,
            name,
            photo,
            links,
            bio,
        }): Parameters<SaveContributor>,
    ) -> Reply {
        let contributor = qed_core::contributors::Contributor {
            id: id.unwrap_or_default(),
            name,
            photo,
            links: links
                .unwrap_or_default()
                .into_iter()
                .map(|link| qed_core::contributors::ContributorLink {
                    title: link.title,
                    url: link.url,
                })
                .collect(),
            bio: bio.unwrap_or_default(),
        };
        let saved = qed_core::contributors::save(&self.root, &contributor).map_err(text)?;
        self.record()?;
        Ok(format!("Saved {} as {}.", saved.name, saved.id))
    }

    #[tool(
        description = "Deletes a contributor, unless an episode or the podcast's team still lists them (they're named then)."
    )]
    async fn delete_contributor(
        &self,
        Parameters(ContributorId { id }): Parameters<ContributorId>,
    ) -> Reply {
        let site = site::open(&self.root).map_err(text)?;
        qed_core::contributors::delete(&site, &id).map_err(text)?;
        self.record()?;
        Ok(format!("Deleted {id}."))
    }

    #[tool(
        description = "What changed since the site was last published to each of its targets. Publishing itself is done by the site owner in the app."
    )]
    async fn changes_since_publish(&self) -> Reply {
        let targets = target::load(&self.root).map_err(text)?;
        if targets.is_empty() {
            return Ok("The site has no publish targets yet.".to_string());
        }
        let mut out = String::new();
        for target in &targets {
            let since = history::since_publish(&self.root, target.name()).map_err(text)?;
            match since.published_at {
                None => out.push_str(&format!("{}: never published.\n", target.name())),
                Some(_) if since.changes.is_empty() => {
                    out.push_str(&format!("{}: up to date.\n", target.name()));
                }
                Some(_) => out.push_str(&format!(
                    "{}: {} files changed: {}\n",
                    target.name(),
                    since.changes.len(),
                    since.changes.join(", ")
                )),
            }
        }
        Ok(out)
    }

    #[tool(
        description = "The site's versions, newest first, or only those that changed one file. The newest may be the open version, which collects saves until it's closed."
    )]
    async fn list_versions(&self, Parameters(Versions { file }): Parameters<Versions>) -> Reply {
        let versions = history::versions(&self.root, file.as_deref()).map_err(text)?;
        let mut out = String::new();
        for version in versions.iter().take(50) {
            let open = if version.open { " (open)" } else { "" };
            out.push_str(&format!(
                "{} · {}{open} · {}\n",
                &version.id[..8.min(version.id.len())],
                version.summary,
                version.author
            ));
        }
        Ok(out)
    }

    #[tool(
        description = "Closes the open version with a note saying what changed, so the site owner finds it in Versions. Use it after a set of changes that belong together."
    )]
    async fn save_version(&self, Parameters(Note { note }): Parameters<Note>) -> Reply {
        match history::save_version(&self.root, &note).map_err(text)? {
            Some(version) => Ok(format!("Saved version \"{}\".", version.summary)),
            None => Ok("Nothing changed since the last version.".to_string()),
        }
    }
}

impl Qed {
    /// Records the change in the site's history, as a save in the app does.
    fn record(&self) -> Result<(), String> {
        history::record_save(&self.root).map(|_| ()).map_err(text)
    }
}

#[tool_handler(router = self.tool_router)]
impl ServerHandler for Qed {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new("qed", env!("CARGO_PKG_VERSION")))
            .with_instructions(INSTRUCTIONS)
    }
}

/// The guide, with the names of q.e.d.'s themes at the end, so it can't
/// fall behind the app's.
fn full_guide() -> String {
    format!(
        "{GUIDE}\n## Themes\n\nFor `theme` in site.toml: {}.\n\n## Icons\n\nFor `:icon-name:` in text and `icon` in page settings, q.e.d. has the {} Tabler icons \
         (https://tabler.io/icons): outline ones, and filled ones whose name ends in `-filled` \
         (`heart-filled`), brand logos among them (`brand-mastodon`, `brand-github`). find_icons \
         searches them by name and by what they show. A site's own icons are the images in \
         `media/icons/`, used by their file name without the extension (`media/icons/rails.svg` \
         is `:icon-rails:`); list_files shows them.\n",
        qed_core::theme::THEMES.join(", "),
        qed_core::icons::count()
    )
}

/// A tool's answer with notes to act on after it, if there are any.
fn with_notes(answer: String, notes: &[String]) -> String {
    if notes.is_empty() {
        answer
    } else {
        format!("{answer}\n\nTo fix:\n- {}", notes.join("\n- "))
    }
}

/// How many of the site's pages are posts: those with a date.
fn posts(site: &site::Site) -> usize {
    site.pages
        .iter()
        .filter(|page| page.content.front.date.is_some())
        .count()
}

fn text(error: impl std::fmt::Display) -> String {
    error.to_string()
}

fn parse_library(name: Option<&str>) -> Result<Library, String> {
    match name.unwrap_or("media") {
        "media" => Ok(Library::Media),
        "assets" => Ok(Library::Assets),
        "static" => Ok(Library::Static),
        "audio" => Ok(Library::Audio),
        "transcripts" => Ok(Library::Transcripts),
        other => Err(format!(
            "\"{other}\" isn't a library: use media, assets, static, audio or transcripts"
        )),
    }
}

/// What keeps [`serve`] from starting or running.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The folder isn't a q.e.d. site: a wrong path in the assistant's
    /// settings shows up right away.
    #[error(transparent)]
    Site(#[from] SiteError),
    /// The threads that answer the assistant couldn't start.
    #[error("couldn't start: {0}")]
    Runtime(#[from] std::io::Error),
    /// The conversation with the assistant broke off.
    #[error("{0}")]
    Protocol(String),
}

/// Answers the assistant on stdin and stdout, for the site in `root`,
/// until it hangs up.
pub fn serve(root: &Path) -> Result<(), Error> {
    site::open(root)?;
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    runtime.block_on(async {
        let server = Qed::new(root.to_path_buf())
            .serve(rmcp::transport::stdio())
            .await
            .map_err(|error| Error::Protocol(error.to_string()))?;
        server
            .waiting()
            .await
            .map_err(|error| Error::Protocol(error.to_string()))?;
        Ok(())
    })
}
