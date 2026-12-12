import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { withMermaid } from "vitepress-plugin-mermaid";
import {
  DEFAULT_SITE_DESCRIPTION,
  OG_HEIGHT,
  OG_WIDTH,
  extractPageDescription,
  generateOgImages,
  getCategoryLabel,
  getOgImageRelPath,
  getRoutePath,
  resolveSiteUrl,
} from "./og.mjs";
import { generateLlmsFiles } from "./llms.mjs";

const siteUrl = resolveSiteUrl();
const ogPages = new Map<
  string,
  {
    title: string;
    description: string;
    category: string;
    routePath: string;
    ogImageRelPath: string;
  }
>();

const config = withMermaid({
  title: "monte",
  description: DEFAULT_SITE_DESCRIPTION,
  head: [
    ["link", { rel: "icon", href: "/favicon.ico", sizes: "any" }],
    ["link", { rel: "icon", type: "image/png", sizes: "16x16", href: "/favicon-16x16.png" }],
    ["link", { rel: "icon", type: "image/png", sizes: "32x32", href: "/favicon-32x32.png" }],
    ["link", { rel: "icon", type: "image/png", sizes: "48x48", href: "/favicon-48x48.png" }],
    ["link", { rel: "apple-touch-icon", sizes: "180x180", href: "/apple-touch-icon.png" }],
    ["link", { rel: "manifest", href: "/site.webmanifest" }],
  ],
  srcDir: "./content",
  outDir: "./dist",
  cleanUrls: true,
  ignoreDeadLinks: true,
  markdown: {
    html: false,
    config(md) {
      const repoGithubUrl = "https://github.com/monad-xyz/monte";
      const configDir = path.dirname(fileURLToPath(import.meta.url));
      const repoRoot = path.resolve(configDir, "../../..");
      const docsRoot = path.join(repoRoot, "docs");
      const externalUrlRe = /^(?:[a-z]+:|\/\/)/i;
      const readmeLinkRe = /(^|\/)README\.md(?=$|[?#])/i;

      md.core.ruler.push("rewrite-docs-links", (state) => {
        const relativePath = state.env?.relativePath as string | undefined;
        const pageDir = relativePath
          ? path.dirname(path.join(docsRoot, relativePath))
          : null;

        const rewriteTokens = (tokens: typeof state.tokens) => {
          for (const token of tokens) {
            if (token.type === "link_open") {
              const hrefIndex = token.attrIndex("href");
              if (hrefIndex >= 0 && token.attrs) {
                const href = token.attrs[hrefIndex][1];
                if (
                  !externalUrlRe.test(href) &&
                  !href.startsWith("#") &&
                  !href.startsWith("/")
                ) {
                  const match = href.match(/^([^?#]*)(.*)$/);
                  const rawPath = match?.[1] ?? "";
                  const suffix = match?.[2] ?? "";

                  if (rawPath && pageDir) {
                    const resolved = path.resolve(pageDir, decodeURI(rawPath));
                    const relToDocs = path.relative(docsRoot, resolved);
                    const isOutsideDocs =
                      relToDocs.startsWith("..") || path.isAbsolute(relToDocs);

                    if (isOutsideDocs) {
                      const relToRepo = path.relative(repoRoot, resolved);
                      if (
                        !relToRepo.startsWith("..") &&
                        !path.isAbsolute(relToRepo)
                      ) {
                        if (!relToRepo) {
                          token.attrs[hrefIndex][1] = `${repoGithubUrl}${suffix}`;
                          continue;
                        }
                        // Vercel deployments strip non-docs repo files via .vercelignore,
                        // so rewrite in-repo paths to GitHub even when absent on disk.
                        const kind = fs.existsSync(resolved)
                          ? fs.statSync(resolved).isDirectory()
                            ? "tree"
                            : "blob"
                          : rawPath.endsWith("/")
                            ? "tree"
                            : "blob";
                        const githubPath = relToRepo
                          .split(path.sep)
                          .map(encodeURIComponent)
                          .join("/");
                        token.attrs[hrefIndex][1] = `${repoGithubUrl}/${kind}/main/${githubPath}${suffix}`;
                        continue;
                      }
                    }
                  }

                  if (readmeLinkRe.test(href)) {
                    token.attrs[hrefIndex][1] = href.replace(
                      readmeLinkRe,
                      "$1index.md"
                    );
                  }
                }
              }
            }
            if (token.children) {
              rewriteTokens(token.children);
            }
          }
        };
        rewriteTokens(state.tokens);
      });
    },
  },
  rewrites: {
    "README.md": "index.md",
    "(.*)/README.md": "(.*)/index.md",
  },
  transformPageData(pageData, ctx) {
    if (pageData.frontmatter?.description) {
      return;
    }
    const sourcePath = path.join(ctx.siteConfig.srcDir, pageData.filePath);
    if (fs.existsSync(sourcePath)) {
      const markdown = fs.readFileSync(sourcePath, "utf8");
      pageData.description = extractPageDescription(
        markdown,
        DEFAULT_SITE_DESCRIPTION
      );
    }
  },
  transformHead({ pageData }) {
    if (!pageData.relativePath || pageData.isNotFound) {
      return [];
    }

    const routePath = getRoutePath(pageData.relativePath);
    const ogImageRelPath = getOgImageRelPath(pageData.relativePath);
    const ogImageUrl = `${siteUrl}/${ogImageRelPath}`;
    const pageUrl = `${siteUrl}${routePath}`;
    const rawTitle = pageData.title || "monte";
    const ogTitle =
      routePath === "/"
        ? "monte — Rust & Python Market-Making Framework"
        : `${rawTitle} | monte`;
    const cardTitle =
      routePath === "/" ? "Rust & Python Market-Making Framework" : rawTitle;
    const description = pageData.description || DEFAULT_SITE_DESCRIPTION;
    const category = getCategoryLabel(pageData.relativePath);

    ogPages.set(pageData.relativePath, {
      title: cardTitle,
      description,
      category,
      routePath,
      ogImageRelPath,
    });

    return [
      [
        "meta",
        {
          property: "og:type",
          content: routePath === "/" ? "website" : "article",
        },
      ],
      ["meta", { property: "og:site_name", content: "monte" }],
      ["meta", { property: "og:title", content: ogTitle }],
      ["meta", { property: "og:description", content: description }],
      ["meta", { property: "og:url", content: pageUrl }],
      ["meta", { property: "og:image", content: ogImageUrl }],
      ["meta", { property: "og:image:width", content: String(OG_WIDTH) }],
      ["meta", { property: "og:image:height", content: String(OG_HEIGHT) }],
      ["meta", { property: "og:image:type", content: "image/png" }],
      ["meta", { property: "og:image:alt", content: ogTitle }],
      ["meta", { name: "twitter:card", content: "summary_large_image" }],
      ["meta", { name: "twitter:title", content: ogTitle }],
      ["meta", { name: "twitter:description", content: description }],
      ["meta", { name: "twitter:image", content: ogImageUrl }],
    ];
  },
  async buildEnd(siteConfig) {
    const startMs = Date.now();
    const count = await generateOgImages(ogPages, siteConfig.outDir, siteUrl);
    ogPages.clear();
    console.log(
      `Generated ${count} OpenGraph images in ${((Date.now() - startMs) / 1000).toFixed(2)}s`
    );

    const llmsResult = generateLlmsFiles({
      srcDir: siteConfig.srcDir,
      outDir: siteConfig.outDir,
      siteUrl,
      sidebar: siteConfig.site.themeConfig?.sidebar,
    });
    console.log(
      `Generated llms.txt (${(llmsResult.llmsBytes / 1024).toFixed(1)} KiB) and llms-full.txt (${(llmsResult.fullBytes / 1024).toFixed(1)} KiB) for ${llmsResult.pageCount} pages`
    );
  },
  themeConfig: {
    logo: {
      light: "/monte-logo-black.svg",
      dark: "/monte-logo-white.svg",
    },
    siteTitle: false,
    search: {
      provider: "local",
    },
    nav: [
      { text: "Docs", link: "/" },
      { text: "Quickstart", link: "/quickstart" },
      { text: "Architecture", link: "/architecture/overview" },
      { text: "Venues", link: "/venues/market-data/" },
      {
        text: "Interactive Demos",
        items: [
          { text: "Signal Viewer Demo ↗", link: "/demo/signal-viewer/", target: "_self" },
          { text: "LiveViewer Demo ↗", link: "/demo/live-viewer/", target: "_self" },
        ],
      },
    ],
    sidebar: [
      {
        text: "Start Here",
        items: [
          { text: "Overview", link: "/" },
          { text: "Trading Primer (New to Quant?)", link: "/trading-primer" },
          { text: "Quickstart (5-Min Local)", link: "/quickstart" },
          { text: "First Custom Experiment", link: "/core-workflow/first-experiment" },
          { text: "Quant Workflow", link: "/quant-workflow" },
          { text: "System Overview", link: "/architecture/overview" },
          { text: "Glossary", link: "/glossary" },
          { text: "Troubleshooting & FAQ", link: "/troubleshooting" },
          { text: "Interactive Signal Viewer Demo ↗", link: "/demo/signal-viewer/", target: "_self" },
          { text: "Interactive LiveViewer Demo ↗", link: "/demo/live-viewer/", target: "_self" },
        ],
      },
      {
        text: "Core Concepts",
        items: [
          { text: "Market Data", link: "/concepts/market-data" },
          { text: "Signals", link: "/concepts/signals" },
          { text: "Actors", link: "/concepts/actors/" },
          { text: "Strategies", link: "/concepts/strategies/" },
        ],
      },
      {
        text: "Deep Concepts",
        collapsed: true,
        items: [
          { text: "Timestamps", link: "/concepts/timestamps" },
          { text: "Signal Callbacks", link: "/concepts/signal-callbacks" },
          { text: "Strategy Config", link: "/concepts/strategies/config" },
          { text: "Order Management", link: "/concepts/order-management" },
          {
            text: "Execution & Simulator Semantics",
            link: "/concepts/execution-and-simulator-semantics",
          },
          { text: "Simulator Fill Model", link: "/concepts/simulator-fill-model/" },
        ],
      },
      {
        text: "Research Workflow",
        collapsed: true,
        items: [
          { text: "Sample Signals", link: "/core-workflow/signal-sampling" },
          { text: "Signal Viewer", link: "/core-workflow/signal-viewer" },
          { text: "Fit a Model", link: "/core-workflow/fitting-a-model" },
          { text: "Build a Strategy & Simulate", link: "/core-workflow/build-a-strategy" },
          { text: "Post-Trade Analysis", link: "/core-workflow/post-trade-analysis" },
          { text: "Write a New Signal", link: "/core-workflow/writing-a-new-signal" },
          {
            text: "Signal Research Best Practices",
            link: "/core-workflow/signal-research-best-practices",
          },
          { text: "Feed Replay", link: "/core-workflow/feed-replay" },
          { text: "Profiling", link: "/core-workflow/profiling" },
          { text: "Testing", link: "/core-workflow/testing" },
        ],
      },
      {
        text: "Signals",
        link: "/signals/",
        collapsed: true,
        items: [
          {
            text: "Price and Depth",
            collapsed: true,
            items: [
              { text: "Midpoint", link: "/signals/midpoint" },
              { text: "Microprice", link: "/signals/microprice" },
              { text: "PriceForSize", link: "/signals/price-for-size" },
              { text: "PriceForNotional", link: "/signals/price-for-notional" },
              {
                text: "PriceForRestingQuantity",
                link: "/signals/price-for-resting-quantity",
              },
              { text: "BookField", link: "/signals/book-field" },
              { text: "PassiveOFIImpulse", link: "/signals/passive-ofi-impulse" },
            ],
          },
          {
            text: "Trade and Metadata",
            collapsed: true,
            items: [
              { text: "TradeAttrImpulse", link: "/signals/trade-attr-impulse" },
              {
                text: "TradePacketAccumulatorImpulse",
                link: "/signals/trade-packet-accumulator-impulse",
              },
              { text: "BlockchainAttr", link: "/signals/blockchain-attr" },
              { text: "MarketDataCounter", link: "/signals/market-data-counter" },
            ],
          },
          {
            text: "Time and State",
            collapsed: true,
            items: [
              { text: "TimeClock", link: "/signals/time-clock" },
              { text: "Now", link: "/signals/now" },
              { text: "Hold", link: "/signals/hold" },
              { text: "PreviousPacket", link: "/signals/previous-packet" },
              { text: "Accumulator", link: "/signals/accumulator" },
              { text: "Aggregate", link: "/signals/aggregate" },
            ],
          },
          {
            text: "Smoothing and Bands",
            collapsed: true,
            items: [
              { text: "EMA", link: "/signals/ema" },
              { text: "WeightedEMA", link: "/signals/weighted-ema" },
              { text: "VolumeClockedEMA", link: "/signals/volume-clocked-ema" },
              { text: "BollingerBand", link: "/signals/bollinger-band" },
            ],
          },
          {
            text: "Math and Control Flow",
            collapsed: true,
            items: [
              { text: "Expression", link: "/signals/expression" },
              { text: "LinearCombination", link: "/signals/linear-combination" },
              { text: "TreeEnsemble", link: "/signals/tree-ensemble" },
              { text: "Cond", link: "/signals/cond" },
              { text: "Constant", link: "/signals/constant" },
              { text: "Invalid", link: "/signals/invalid" },
            ],
          },
          { text: "Fit Signals", link: "/signals/fit-signals" },
        ],
      },
      {
        text: "Recipes",
        collapsed: false,
        items: [
          { text: "All Recipes", link: "/recipes/" },
          {
            text: "Developing a New Signal: PassiveOFIImpulse",
            link: "/recipes/developing-a-new-signal",
          },
        ],
      },
      {
        text: "Venues",
        collapsed: true,
        items: [
          {
            text: "Market Data by Venue",
            link: "/venues/market-data/",
            collapsed: true,
            items: [
              { text: "Kuru (KURU2)", link: "/venues/market-data/kuru2" },
              { text: "HelloTrade", link: "/venues/market-data/hellotrade" },
              { text: "Crystal", link: "/venues/market-data/crystal" },
              { text: "Travix", link: "/venues/market-data/travix" },
              { text: "Uniswap v3 (UNIV3)", link: "/venues/market-data/univ3" },
              { text: "Uniswap v4 (UNIV4)", link: "/venues/market-data/univ4" },
              { text: "Aftermath Perps (AFPERPS)", link: "/venues/market-data/aftermath-perps" },
              { text: "Extended", link: "/venues/market-data/extended" },
              { text: "Hyperliquid", link: "/venues/market-data/hyperliquid" },
              { text: "Lighter", link: "/venues/market-data/lighter" },
              { text: "ATLAS", link: "/venues/market-data/atlas" },
              { text: "Binance", link: "/venues/market-data/binance" },
              { text: "Bitget", link: "/venues/market-data/bitget" },
              { text: "Bybit", link: "/venues/market-data/bybit" },
              { text: "Crypto.com (CDC)", link: "/venues/market-data/cdc" },
              { text: "Coinbase", link: "/venues/market-data/coinbase" },
              { text: "Gate", link: "/venues/market-data/gate" },
              { text: "Kraken", link: "/venues/market-data/kraken" },
              { text: "KuCoin", link: "/venues/market-data/kucoin" },
              { text: "OKX", link: "/venues/market-data/okx" },
              { text: "Polymarket", link: "/venues/market-data/polymarket" },
              { text: "Upbit", link: "/venues/market-data/upbit" },
              { text: "NASDAQ", link: "/venues/market-data/nasdaq" },
              { text: "NYSE", link: "/venues/market-data/nyse" },
              { text: "NYSE Arca", link: "/venues/market-data/arca" },
              { text: "Cboe BZX (BATS)", link: "/venues/market-data/bats" },
              { text: "Cboe EDGX", link: "/venues/market-data/edgx" },
              { text: "IEX", link: "/venues/market-data/iex" },
              { text: "Databento Blended Markets", link: "/venues/market-data/databento" },
              { text: "Pyth Pro", link: "/venues/market-data/pyth" },
            ],
          },
          {
            text: "Order Entry by Venue",
            link: "/venues/order-entry/",
            collapsed: true,
            items: [
              { text: "Kuru (KURU2)", link: "/venues/order-entry/kuru2" },
              { text: "HelloTrade", link: "/venues/order-entry/hellotrade" },
              { text: "Crystal", link: "/venues/order-entry/crystal" },
              { text: "Travix", link: "/venues/order-entry/travix" },
              { text: "Uniswap v3 (UNIV3)", link: "/venues/order-entry/univ3" },
              { text: "Uniswap v4 (UNIV4)", link: "/venues/order-entry/univ4" },
              { text: "Aftermath Perps (AFPERPS)", link: "/venues/order-entry/aftermath-perps" },
              { text: "Extended", link: "/venues/order-entry/extended" },
              { text: "Hyperliquid", link: "/venues/order-entry/hyperliquid" },
              { text: "Lighter", link: "/venues/order-entry/lighter" },
              { text: "ATLAS", link: "/venues/order-entry/atlas" },
              { text: "Binance", link: "/venues/order-entry/binance" },
              { text: "Bybit", link: "/venues/order-entry/bybit" },
              { text: "Coinbase", link: "/venues/order-entry/coinbase" },
              { text: "Kraken", link: "/venues/order-entry/kraken" },
              { text: "OKX", link: "/venues/order-entry/okx" },
              { text: "Polymarket", link: "/venues/order-entry/polymarket" },
            ],
          },
        ],
      },
      {
        text: "Production & Operations",
        collapsed: true,
        items: [
          { text: "Production Setup", link: "/operations/production-setup" },
          { text: "Host Roles", link: "/operations/host-roles" },
          { text: "Deployment", link: "/operations/deployment" },
          { text: "Host Tuning", link: "/operations/host-tuning" },
          { text: "Segment Pipeline & Troubleshooting", link: "/operations/segment-pipeline" },
          { text: "NATS Server", link: "/operations/nats-server" },
          { text: "Users & Permissions", link: "/operations/users-and-permissions" },
          { text: "Live Recording Setup", link: "/operations/recorder-setup/" },
          { text: "Data Backfill", link: "/operations/data-backfill/" },
          { text: "Data Dashboard", link: "/operations/dashboard" },
          { text: "Market Stats", link: "/operations/market-stats" },
          { text: "Running Live Strategies", link: "/operations/live-strategies" },
          { text: "Strategy Repo", link: "/operations/strategy-repo" },
          { text: "LiveViewer", link: "/core-workflow/live-viewer/" },
        ],
      },
      {
        text: "Internals & Reference",
        collapsed: true,
        items: [
          { text: "Recording", link: "/architecture/recording" },
          { text: "Segment Index", link: "/architecture/segment-index" },
          { text: "Market Definitions", link: "/architecture/market-definitions" },
          { text: "Market Data Feeds", link: "/architecture/market-data-feeds" },
          { text: "Feed Validity", link: "/architecture/feed-validity" },
          { text: "Packet Lifecycle", link: "/architecture/packet-lifecycle" },
          { text: "Prod Strategy Architecture", link: "/architecture/prod-strategy-architecture" },
          { text: "Config Schema", link: "/reference/config-schema" },
          { text: "CLI Commands", link: "/reference/cli-commands" },
          { text: "Instruments", link: "/reference/instruments" },
        ],
      },
    ],
    socialLinks: [
      { icon: "github", link: "https://github.com/monad-xyz/monte" },
      {
        icon: "telegram",
        link: "https://t.me/monte_users",
        ariaLabel: "Telegram user discussion",
      },
    ],
  },
});

// vitepress-plugin-mermaid injects "debug" into optimizeDeps.include even though
// mermaid v11 no longer depends on it, which breaks `vitepress dev`.
if (config.vite?.optimizeDeps?.include) {
  config.vite.optimizeDeps.include = config.vite.optimizeDeps.include.filter(
    (dep: string) => dep !== "debug"
  );
}

export default config;
