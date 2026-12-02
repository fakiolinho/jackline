# Name Clearance Check: "Kedge" (open-source language + runtime for AI agents)

Snapshot date: 2026-12-02. This is a desk-research findings memo, NOT legal advice and not a formal trademark clearance opinion. Registry/API results below were queried live on 2026-12-02 via curl (crates.io, PyPI, npm, GitHub API, Homebrew API, Docker Hub API, rdap.org, `whois`). Official trademark databases (USPTO, EUIPO eSearch, WIPO GBD, UKIPO) could NOT be queried directly from this environment (JS-heavy search UIs; Justia returned HTTP 403; markinton.com did not resolve), so all trademark findings come from web-search snippets of third-party aggregators and must be re-verified by counsel.

## Trademarks (USPTO / EUIPO / WIPO / UKIPO), classes 9 and 42

### Takeaway
No KEDGE word mark covering Class 42 (SaaS / software development) was found, but several US filings for "KEDGE" exist (some in Class 9 owned by a Dutch company, Kedge Holding B.V., with conflicting live/dead status in aggregators), and KEDGE Business School holds Class 41 (education) rights. Status of the Class 9 marks is the key item to verify on USPTO TSDR before adopting the name.

### Cited Findings
- US serial 79197971 / Reg. 5268482 "KEDGE", filed 2016 via Madrid, owner a Dutch B.V. (reported as Kedge Holding B.V.); aggregator snippets list Classes 9 and 19 (Class 19 = building materials). Justia snippet showed "registered"; another aggregator (markinton) reportedly shows a cancellation date of 2024-03-08 — status CONFLICTING — [Justia](https://trademarks.justia.com/791/97/kedge-79197971.html); [Markinton](https://markinton.com/trademark/kedge-79197971) (both not fetchable directly; data from search snippets)
- US serial 79145220 "KEDGE" (Reg. 4611923, 2014), same Dutch owner, Classes 9 and 19, reported cancelled for failure to file Section 71 declaration — [Justia](https://trademarks.justia.com/791/45/kedge-79145220.html)
- Older US KEDGE filings 79036887 and 79031782 (2007-era; Reg. 3312977 / 3286651) reported cancelled/dead — [Justia](https://trademarks.justia.com/790/36/kedge-79036887.html); [Markinton](https://markinton.com/trademark/kedge-79031782)
- "K.EDGE" US serial 79249771 / Reg. 5963911, registered, covers software and mobile apps for recording, analyzing and visualizing machine data (Class 9) — owner not visible in snippet. Phonetically/visually close to KEDGE in Class 9 — [Justia](https://trademark.justia.com/792/49/k-79249771.html)
- KEDGE BUSINESS SCHOOL: US registration No. 5572510 (filed 2013-01-14, registered 2018-10-02), Class 41 business courses/training, "BUSINESS SCHOOL" disclaimed; related serial 79128322 owned by the Chambers of Commerce of Aix-Marseille-Provence and Bordeaux Gironde (ownership details conflict across aggregators) — [trademarkregistration.app](https://trademarkregistration.app/Trademark/Details/79131941); [Markinton 79128322](https://markinton.com/trademark/kedge-79128322); [Justia owner page: Groupe KEDGE Business School](https://trademarks.justia.com/owners/groupe-kedge-business-school-5099955)
- KEDGE Business School was formed in 2013 by merging BEM Bordeaux and Euromed Management (Marseille); AACSB-accredited — [Wikipedia](https://www.wikipedia.org/wiki/Euromed_Management); [AACSB](https://www.aacsb.edu/accredited/k/kedge-business-school)
- Software company using the name: "Kedge" (kedgesystems.com), a Science Park Graz (Austria) incubatee making smartphone-based software to coordinate materials/machines on industrial yards (recycling, quarries, sawmills) — [Science Park Graz](https://www.sciencepark.at/p/kedge/)
- Web search found no other AI/software company named "Kedge" beyond those listed here and the developer projects in the next section — [search via Science Park result set](https://www.sciencepark.at/p/kedge/)

### Inferences
- Class 41 (KEDGE Business School) is unlikely to block a software/dev-tool use by itself, but the school is a large, well-known brand in France/EU and may oppose EU/FR filings or object to confusingly similar branding (e.g. education/training offerings around the language).
- The Dutch Kedge Holding B.V. Class 9 mark(s) are the most relevant US prior rights; if Reg. 5268482 is truly cancelled, US Class 9 may be clear, but its goods appear tied to building materials, which may reduce likelihood-of-confusion anyway.
- K.EDGE (Class 9 software, registered) is a plausible likelihood-of-confusion citation for any future KEDGE Class 9 application.
- Kedge Systems (Austria) has common-law/possibly EU rights in software for industrial logistics — different field, but same Class 9/42 territory.

### Gaps
- Could not directly query USPTO Trademark Search/TSDR, EUIPO eSearch, WIPO Global Brand Database or UKIPO. No EUIPO, WIPO or UK KEDGE record was confirmed or ruled out. Kedge Holding B.V.'s international registration (Madrid) likely designates EU countries — unverified.
- Exact current status (live/cancelled) of Reg. 5268482 is contradictory across sources.
- Whether Kedge Systems, kedge.dev (see below) or openkedge have filed trademark applications is unknown (recent filings may not yet be indexed by aggregators).
- No "Kedge.ai" company was identified (domain is registered but showed no website content).

## Existing software projects and package-registry availability

### Takeaway
The plain name "kedge" is taken on crates.io, PyPI, npm, GitHub (user) and Docker Hub — and, critically, the crates.io "kedge" crate (July 2026) describes itself as an AI agent execution harness, and an active 2026 GitHub account "openkedge" ships AI-agent protocols (KedgeFlow, KedgeSpec). The "kedge-lang"/"kedgelang" variants are free everywhere checked.

### Cited Findings
- crates.io `kedge`: TAKEN — v0.4.0, created 2026-07-24, updated 2026-07-28, 87 downloads, description "A high-throughput, deterministic AI agent execution harness and verification engine", repo github.com/nlj3/kedge (repo now returns 404 / not public) — [crates.io API](https://crates.io/api/v1/crates/kedge)
- PyPI `kedge`: TAKEN — v0.0.11, "Turn manual Excel processes into reviewable, reproducible marimo notebooks", repo OpenAfterHours/kedge (created 2026-07-25, last push 2026-11-09, 0 stars) — [PyPI](https://pypi.org/pypi/kedge/json)
- npm `kedge`: TAKEN — v2.2.1, "Easy to use global state hook for React" (MattStypa/kedge), created 2018-11-01, last modified 2022-05-07 — [npm registry](https://registry.npmjs.org/kedge)
- crates.io / PyPI / npm `kedge-lang` and `kedgelang`: all 404 = AVAILABLE as of 2026-12-02 — [crates.io](https://crates.io/api/v1/crates/kedge-lang), [PyPI](https://pypi.org/pypi/kedgelang/json), [npm](https://registry.npmjs.org/kedgelang)
- GitHub `kedge`: TAKEN by an individual User account (created 2013, 13 repos, recent repos are app privacy-policy pages) — [GitHub API](https://api.github.com/users/kedge)
- GitHub `kedge-lang` and `kedgelang`: 404 = AVAILABLE as user/org names — [GitHub API](https://api.github.com/users/kedgelang)
- kedgeproject/kedge (Kubernetes declarative app definitions, by Red Hat-affiliated contributors): 299 stars, Apache-2.0, ARCHIVED, last push 2018-04-17; GitHub org created 2017; Go module indexed on pkg.go.dev; Docker Hub org `kedge` ("Kedge Project", 2017) with image kedge/kedge (378 pulls, last updated 2018) — [GitHub](https://github.com/kedgeproject/kedge); [Docker Hub](https://hub.docker.com/v2/orgs/kedge/); [pkg.go.dev](https://pkg.go.dev/github.com/kedgeproject/kedge)
- improbable-eng/kedge ("kEdge - Kubernetes Edge Proxy for gRPC and HTTP"): 258 stars, archived, last push 2020 — [GitHub search](https://api.github.com/search/repositories?q=kedge+in:name&sort=stars)
- GitHub repo-name search "kedge": 285 results total; others are small (kordless/kedge 22 stars, 2011; liut/kedge BitTorrent engine 5 stars, active 2026) — [GitHub search](https://api.github.com/search/repositories?q=kedge+in:name&sort=stars)
- AI-agent space collisions found via GitHub search "kedge agent" (2026): openkedge/openkedge (8 stars, "Open protocol that kedges passive cloud infra into self-protected agentic systems"), openkedge/kedgeflow (agent control-plane/data-plane protocol, created 2026-09-30), openkedge/kedgespec ("Declarative Agent Controls as Code", pushed 2026-12-02); also faroukobayanju/kedge (supervisor for coding agents, hackathon), frekramp/kedge (AI trader spending limit), batjaa/kedge (spec-review platform), gaganTakIITD/kedger (CLI for coding agents) — [GitHub search](https://api.github.com/search/repositories?q=kedge+agent)
- Homebrew formula `kedge` and cask `kedge`: 404 = no such formula/cask — [Homebrew API](https://formulae.brew.sh/api/formula/kedge.json)
- Docker Hub namespace `kedge`: TAKEN (Kedge Project org) — [Docker Hub API](https://hub.docker.com/v2/orgs/kedge/)

### Inferences
- The AI-agent semantic field is getting crowded with "kedge": at least one crate and one active open-source org (openkedge) use Kedge specifically for AI-agent infrastructure in H2 2026. This is the most material non-trademark risk (user confusion, SEO dilution, and those parties potentially filing trademarks first).
- Package naming would need a suffix (`kedge-lang`, `kedgelang`) or acquiring the existing names (the npm package is dormant since 2022 and could be requested via npm's dispute process; the crates.io crate is recent and active-ish).
- The archived kedgeproject (Kubernetes) still dominates "kedge" GitHub/Docker search results.

### Gaps
- Did not check Go module paths beyond pkg.go.dev for kedgeproject, nor conda-forge, RubyGems, Maven, NuGet, VS Code Marketplace, or social handles (X, Bluesky, Discord).
- The crates.io `kedge` source repo (nlj3/kedge) is no longer public; author/intent unknown.

## Domains

### Takeaway
All the short-name domains requested are registered (kedge.dev, .ai, .io, .sh, .run, plus .com/.org); only the "lang" variants (kedgelang.org, kedge-lang.org, likely kedgelang.dev) appear unregistered. Notably, kedge.dev and kedge.run host a live developer platform branded "kedge".

### Cited Findings
- kedge.dev: REGISTERED 2026-01-07 (Cloudflare registrar, expires 2027-01-07); live site "kedge — deploy websites and apps" — a cloud hosting/deploy platform (SSH/Git publish, dev machines, coding agents), contact support@kedge.dev, operator not named — [rdap.org](https://rdap.org/domain/kedge.dev); [kedge.dev](https://kedge.dev)
- kedge.run: REGISTERED 2026-03-24 (Cloudflare), same "kedge — deploy websites and apps" site, same Cloudflare nameservers as kedge.dev — [rdap.org](https://rdap.org/domain/kedge.run)
- kedge.ai: REGISTERED 2025-07-14 (GoDaddy, expires 2027-07-14); no page title returned — [rdap.org](https://rdap.org/domain/kedge.ai)
- kedge.io: REGISTERED 2020-02-24 (Dynadot, expires 2027-02-24) — whois (rdap.org has no RDAP for .io)
- kedge.sh: REGISTERED 2026-09-30 (Namecheap, expires 2027-09-30); site titled "Kedge" — whois
- kedge.com: REGISTERED 2013 (GoDaddy); kedge.org: REGISTERED 2019, nameservers ns1/ns2.afternic.com (indicates parked for sale on Afternic) — [rdap.org](https://rdap.org/domain/kedge.org)
- kedgelang.org and kedge-lang.org: "Domain not found" in whois and 404 from rdap.org = appear AVAILABLE — [rdap.org](https://rdap.org/domain/kedgelang.org)
- kedgelang.dev: 404 from rdap.org (Google Registry supports RDAP, so likely AVAILABLE) — [rdap.org](https://rdap.org/domain/kedgelang.dev)

### Inferences
- kedge.dev/kedge.run are a direct developer-tools conflict (hosting + "coding agents"), same audience as an AI-agent language/runtime. This plus openkedge and the crates.io crate makes "Kedge" crowded in exactly the target niche.
- kedge.org may be purchasable via Afternic (price unknown).

### Gaps
- Registrant identities are redacted; could not determine who owns kedge.ai, kedge.io, kedge.sh or whether kedge.dev/.run belong to the same party as openkedge or the crates.io crate.
- Availability ≠ price; premium pricing on .dev/.org for unregistered names not checked.

## CLI binary and file-extension collisions

### Takeaway
No common package manager (Homebrew) ships a `kedge` binary today; the historical kedgeproject Kubernetes tool did ship a `kedge` CLI (archived 2018). `.kg` is already claimed by the Kagsa language; `.kdg` and `.kedge` showed no notable usage.

### Cited Findings
- Homebrew has no `kedge` formula or cask (404) — [Homebrew API](https://formulae.brew.sh/api/formula/kedge.json)
- kedgeproject/kedge distributed a `kedge` CLI and Docker image (archived; last update 2018) — [GitHub](https://github.com/kedgeproject/kedge); [Docker Hub](https://hub.docker.com/v2/repositories/kedge/)
- kedge.dev's platform is used via `ssh kedge.dev ...`; its page does not mention a local `kedge` binary — [kedge.dev](https://kedge.dev)
- `.kg` = Kagsa programming language source files (interpreted, Python-based) — [FileInfo](https://fileinfo.com/extension/kg)
- `.kdg`: no format found in file-extension databases searched — [FileInfo K list](https://fileinfo.com/list/k)

### Inferences
- `kedge` as a CLI name is practically free in mainstream distribution, but the crates.io `kedge` crate (if it has a bin target) and kedge.dev could introduce one; `cargo install kedge` would currently install someone else's crate.
- `.kg` is also widely read as "knowledge graph" and is Kyrgyzstan's ccTLD — weak choice; `.kedge` or `.kdg` look clean.

### Gaps
- Did not inspect whether the crates.io `kedge` crate defines a binary target. Did not check Debian/Ubuntu/Arch/Nix/apt package indexes or Linguist (GitHub language detection) for `.kdg`/`.kedge`.

## Meaning and connotations

### Takeaway
"Kedge" is a well-attested English nautical term — a small anchor, and "kedging" means moving/warping a ship by hauling on a line to a dropped anchor — a positive, fitting metaphor (controlled, incremental progress; getting unstuck). No negative slang/foreign meanings were found, though that check was shallow.

### Cited Findings
- Verb: to move a ship by means of a line attached to a small anchor dropped at a distance in the desired direction; noun: a small anchor used especially in kedging — [Merriam-Webster](https://www.merriam-webster.com/dictionary/kedge)
- Kedge anchors are lighter secondary anchors, also used to refloat grounded vessels — [Wikipedia: Anchor](https://en.wikipedia.org/wiki/Anchor)
- Etymology uncertain; possibly from Middle English "caggen" (to fasten); Merriam-Webster dates first known use to 1627 (John Smith's *A Sea Grammar*); Dictionary.com dates it 1475–85 — conflicting — [Merriam-Webster Word of the Day](https://www.merriam-webster.com/word-of-the-day/kedge-2012-07-14); [Dictionary.com](https://www.dictionary.com/browse/kedge)
- The openkedge project already uses "kedges" as a verb in its tagline for AI agents, showing the metaphor is being used by others in this niche — [GitHub search](https://api.github.com/search/repositories?q=kedge+agent)
- "Kedgeree" (Anglo-Indian rice/fish dish) is a near-homograph; used by a Haskell docs tool (velveteer/kedgeree) — [GitHub search](https://api.github.com/search/repositories?q=kedge+in:name&sort=stars)

### Inferences
- Pronunciation (/kɛdʒ/) is short and memorable but could be misheard as "cadge" (British slang: to scrounge/beg) given the shared etymology — mild.
- In French-speaking markets "KEDGE" is strongly associated with the business school, which may affect search/brand recognition there.

### Gaps
- No systematic check of slang or meanings in other languages (e.g., German, Spanish, Chinese, Japanese, Hindi) was performed; Urban Dictionary not consulted.

## Overall risk summary (for the report writer)
- HIGH practical-confusion risk in the exact niche: crates.io `kedge` (AI agent execution harness, 2026), openkedge org (AI-agent protocols, active Dec 2026), kedge.dev/kedge.run (developer hosting platform with coding agents, 2026).
- MEDIUM trademark risk: KEDGE Class 9 filings by Kedge Holding B.V. (status conflicting), K.EDGE Class 9 software registration, KEDGE Business School (Class 41, strong EU brand), Kedge Systems (Austrian software startup). No Class 42 KEDGE mark found, but official databases were not searched directly.
- Available: `kedge-lang`/`kedgelang` on crates.io, PyPI, npm and GitHub; kedgelang.org, kedge-lang.org, (likely) kedgelang.dev. All short kedge.* domains are taken.
