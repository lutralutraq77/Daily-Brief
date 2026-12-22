"""HTTP + parsing layer for the daily brief. Standard library only.

Every hard-won lesson from live-testing these sources is encoded here rather
than in the collectors, so the collectors stay readable:

- We always send our OWN descriptive User-Agent. Wikimedia hard-403s the default
  Python UA, and the Telegraph inverts the usual rule (it blocks spoofed Chrome
  strings and allows honest ones). Sending an honest UA everywhere sidesteps both.
- urllib does NOT decompress for you the way requests does, so gzip is manual.
- A response body is sniffed before parsing. A captive portal, a retired feed
  301'd to a landing page, and a CDN error page all return HTTP 200 with HTML.
- Undefined HTML entities (`&nbsp;`) make ElementTree throw and take a whole
  feed with them, so bytes are sanitised first.
- `parsedate_to_datetime` returns NAIVE datetimes for `-0000` and RAISES on
  garbage, so mixing feeds crashes a merged sort. Everything goes through
  parse_when().
- Windows here has no IANA tz database: zoneinfo.ZoneInfo('Europe/London')
  raises ZoneInfoNotFoundError. Nothing in this file may import zoneinfo.
"""

from __future__ import annotations

import html as htmllib
import http.client
import json
import random
import re
import socket
import ssl
import unicodedata
import urllib.error
import urllib.parse
import urllib.request
import xml.etree.ElementTree as ET
import zlib
from dataclasses import dataclass, field
from datetime import datetime, timezone
from email.utils import parsedate_to_datetime
from html.parser import HTMLParser

USER_AGENT = "DailyBrief/1.1 (personal daily-brief script; stdlib urllib)"
MAX_BYTES = 5 * 1024 * 1024          # AP served 2 MB of HTML where a feed was expected
DEFAULT_TIMEOUT = 15
RETRY_STATUSES = {408, 429, 500, 502, 503, 504}
MAX_BACKOFF = 8.0                    # the brief has a deadline; do not sleep past it
MIN_RATE_LIMIT_BACKOFF = 3.0         # arXiv's stated limit is one request per 3s
MAX_RETRY_AFTER = 30.0               # longer than this, give up instead of waiting

# Hosts that returned a captive-portal-style body get reported, not parsed.
CONNECTIVITY_URL = "http://www.msftconnecttest.com/connecttest.txt"
CONNECTIVITY_EXPECT = "Microsoft Connect Test"

_ATOM = "{http://www.w3.org/2005/Atom}"
_RDF = "{http://purl.org/rss/1.0/}"
_RDF_ITEM = f"{_RDF}item"          # derived, so the two cannot drift again

# Populated by the first successful response, for the clock-skew check.
# Smallest gap between this machine's clock and a server's Date header, in
# minutes, since reset_clock_check().
server_skew: float | None = None


class FetchError(Exception):
    """Any failure to get a usable body, with a short human-readable reason."""


@dataclass
class Response:
    url: str
    status: int
    body: bytes
    headers: dict = field(default_factory=dict)
    redirected: bool = False

    def json(self):
        return json.loads(self.body.decode("utf-8", "replace"))


def _opener() -> urllib.request.OpenerDirector:
    # Python's default context loads the Windows certificate store, so unlike
    # requests+certifi this does not rot as CAs rotate.
    ctx = ssl.create_default_context()
    return urllib.request.build_opener(urllib.request.HTTPSHandler(context=ctx))


def fetch(
    url: str,
    *,
    timeout: int = DEFAULT_TIMEOUT,
    accept: str = "*/*",
    retries: int = 2,
    user_agent: str = USER_AGENT,
) -> Response:
    """GET a URL and return decoded bytes, or raise FetchError with a reason."""
    last = "unknown error"
    last_status: int | None = None
    retry_after: float | None = None

    for attempt in range(retries + 1):
        if attempt:
            # Jittered backoff. Naive retries are how you turn a transient 429
            # into a lasting block on Open-Meteo / arXiv / ZenQuotes.
            delay = retry_after if retry_after is not None else (2 ** attempt) * (0.5 + random.random())
            if last_status == 429:
                # arXiv asks for one request per 3s, and answering a rate limit
                # 1.5s later is how a transient block becomes a lasting one.
                delay = max(delay, MIN_RATE_LIMIT_BACKOFF)
            # Cap the exponential, never the server's own number: anything over
            # MAX_RETRY_AFTER has already raised below, so what survives here is
            # a wait the brief CAN afford and re-asking early is what earns a block.
            _sleep(delay if retry_after is not None else min(delay, MAX_BACKOFF))
        # retry_after only ever describes the immediately preceding response.
        # It is reassigned only in the HTTPError branch, so without this a 503's
        # Retry-After outlives a subsequent URLError and is slept on again.
        retry_after = None
        try:
            req = urllib.request.Request(
                url,
                headers={
                    "User-Agent": user_agent,
                    "Accept": accept,
                    "Accept-Encoding": "gzip",
                    "Accept-Language": "en-GB,en;q=0.9",
                    "Connection": "close",
                },
            )
            with _opener().open(req, timeout=timeout) as resp:
                raw = resp.read(MAX_BYTES + 1)
                if len(raw) > MAX_BYTES:
                    raise FetchError(f"body exceeded {MAX_BYTES // 1024 // 1024} MB")
                headers = {k.lower(): v for k, v in resp.headers.items()}
                if headers.get("content-encoding", "").lower() == "gzip":
                    # Bound the DECOMPRESSED size too. A 5 MB gzip of repeated
                    # bytes expands to gigabytes, and on Android that is an OOM
                    # kill of the app rather than one failed section.
                    d = zlib.decompressobj(16 + zlib.MAX_WBITS)
                    try:
                        out = d.decompress(raw, MAX_BYTES + 1)
                    except (zlib.error, OSError, EOFError) as exc:
                        raise FetchError(f"gzip decode failed: {exc}") from exc
                    if len(out) > MAX_BYTES:
                        raise FetchError(f"body exceeded {MAX_BYTES // 1024 // 1024} MB")
                    if not d.eof:
                        # decompressobj, unlike gzip.decompress, returns short on
                        # a truncated stream instead of raising. A half feed must
                        # be a named failure, not a mystery XML parse error.
                        raise FetchError("gzip stream truncated")
                    raw = out
                _note_server_date(headers.get("date"))
                final = resp.geturl()
                if urllib.parse.urlparse(final).scheme != "https" and url.startswith("https"):
                    raise FetchError(f"redirected off https to {final}")
                return Response(
                    url=final,
                    status=resp.status,
                    body=raw,
                    headers=headers,
                    redirected=final.rstrip("/") != url.rstrip("/"),
                )
        except urllib.error.HTTPError as exc:
            last = f"HTTP {exc.code}"
            last_status = exc.code
            if exc.code not in RETRY_STATUSES:
                raise FetchError(last) from exc
            # Honour Retry-After when the server sends one. If it wants longer
            # than the brief can wait, stop now and say so rather than burning
            # the remaining attempts on requests that are certain to be refused.
            retry_after = _retry_after_seconds(exc.headers.get("Retry-After"))
            if retry_after is not None and retry_after > MAX_RETRY_AFTER:
                raise FetchError(f"{last}, server asked to wait {retry_after:.0f}s") from exc
        except urllib.error.URLError as exc:
            reason = getattr(exc, "reason", exc)
            if isinstance(reason, ssl.SSLError):
                raise FetchError(f"TLS failure: {reason}") from exc
            last = f"network error: {reason}"
        except http.client.InvalidURL:
            raise FetchError("invalid address") from None
        except http.client.HTTPException as exc:
            # A truncated or garbled response. Not an OSError, so it used to
            # escape and take the whole section down with it.
            last = f"bad response ({type(exc).__name__})"
        except ValueError:
            # Request() and friends put the whole address in the message.
            raise FetchError("invalid address") from None
        except socket.timeout:
            last = f"timed out after {timeout}s"
        except FetchError:
            raise
        except OSError as exc:
            last = f"connection failed: {exc}"

    raise FetchError(last)


def _retry_after_seconds(value: str | None) -> float | None:
    """Parse Retry-After, which is either delta-seconds or an HTTP-date.

    Returns None when the header is absent or unusable, so the caller falls back
    to its own backoff rather than treating a malformed header as "retry now".
    """
    if not value:
        return None
    raw = value.strip()
    if raw.isdigit():
        return float(raw)
    when = parse_when(raw)
    if when is None:
        return None
    return max(0.0, (when - datetime.now(timezone.utc)).total_seconds())


def _sleep(seconds: float) -> None:
    import time

    time.sleep(seconds)


def online() -> tuple[bool, str]:
    """Detect no-network AND captive portals, which return 200 + a login page."""
    try:
        r = fetch(CONNECTIVITY_URL, timeout=8, retries=1)
    except FetchError as exc:
        return False, str(exc)
    text = r.body.decode("utf-8", "replace").strip()
    if CONNECTIVITY_EXPECT not in text:
        return False, "captive portal intercepting requests"
    return True, "ok"


def reset_clock_check() -> None:
    """Forget earlier readings. The Android interpreter outlives a single run."""
    global server_skew
    server_skew = None


def _note_server_date(value: str | None) -> None:
    global server_skew
    when = parse_when(value)
    if when is None:
        return
    # Measured as the response arrives. The smallest reading wins, so one cached
    # response with an old Date cannot accuse a correct clock.
    skew = abs((datetime.now(timezone.utc) - when).total_seconds()) / 60.0
    if server_skew is None or skew < server_skew:
        server_skew = skew


def clock_skew_minutes() -> float | None:
    """Compare the local clock against a server Date header.

    A clock that is a day out makes every date-keyed section confidently wrong
    with no exception anywhere: on-this-day, the weather day index, freshness.
    """
    return server_skew


# ------------------------------------------------------------------ text


def demojibake(s: str) -> str:
    """Repair UTF-8 bytes that were decoded as cp1252 ('New Yearâ€™s Day').

    Parsing from raw bytes does not prevent this: a feed whose XML declaration
    claims ISO-8859-1 while its bytes are really UTF-8 corrupts silently.
    """
    if "Ã" in s or "â€" in s:
        try:
            return s.encode("cp1252").decode("utf-8")
        except (UnicodeEncodeError, UnicodeDecodeError):
            pass
    return s


class _TextExtractor(HTMLParser):
    def __init__(self):
        super().__init__(convert_charrefs=True)
        self.parts: list[str] = []

    def handle_data(self, data):
        self.parts.append(data)


_TAG_NAMES = (
    "a|abbr|acronym|address|area|article|aside|audio|b|bdi|bdo|big|blockquote|body|br|button|"
    "caption|center|cite|code|col|colgroup|data|dd|del|details|dfn|dialog|div|dl|dt|em|embed|"
    "fieldset|figcaption|figure|font|footer|form|h[1-6]|head|header|hr|html|i|iframe|img|input|"
    "ins|kbd|label|legend|li|link|main|map|mark|math|menu|meta|meter|mi|mn|mo|mrow|msub|msup|"
    "nav|noscript|object|ol|optgroup|option|output|p|param|picture|pre|progress|q|rp|rt|ruby|s|"
    "samp|script|section|select|small|source|span|strike|strong|style|sub|summary|sup|svg|"
    "table|tbody|td|template|textarea|tfoot|th|thead|time|title|tr|track|tt|u|ul|var|video|wbr|"
    "jats:[a-z-]+|mml:[a-z-]+"
)
# A '<' that does not open a known tag is text: "k<n", "Vec<T>", "<i and j".
# A tag name must be followed by its end, an attribute or the end of the string (a
# description cut off mid-tag), after any attributes that take no value.
_BARE_ATTRS = "allowfullscreen|autoplay|controls|download|hidden|loop|muted|open|playsinline"
_NOT_A_TAG = re.compile(
    rf"<(?!!|\?|/?(?:{_TAG_NAMES})"
    rf"(?:\s+(?:{_BARE_ATTRS})(?![\w:.-]))*(?:\s*/?>|\s+[\w:.-]+\s*=|\s*$))", re.I
)


def strip_html(s: str) -> str:
    """Remove tags with the stdlib parser. A regex breaks on '<' used as
    less-than and on the unclosed tags real feeds contain."""
    s = _NOT_A_TAG.sub("&lt;", s)
    try:
        ex = _TextExtractor()
        ex.feed(s)
        ex.close()
        return "".join(ex.parts)
    except Exception:  # noqa: BLE001 - malformed markup must never kill a section
        return re.sub(r"<[^>]*>", " ", s)


def clean_text(s: str | None, limit: int = 0) -> str:
    """Normalise anything destined for the brief."""
    if not s:
        return ""
    s = demojibake(s)
    if "<" in s or "&" in s:
        s = strip_html(s)
    s = htmllib.unescape(s)
    s = unicodedata.normalize("NFC", s)
    s = s.replace(" ", " ")          # Wikipedia is full of these
    s = " ".join(s.split())
    if limit and len(s) > limit:
        import textwrap

        s = textwrap.shorten(s, width=limit, placeholder="…")
    return s


def parse_when(s: str | None) -> datetime | None:
    """RFC-2822 / ISO date -> aware UTC datetime, or None.

    parsedate_to_datetime returns a NAIVE datetime for the '-0000' form and
    RAISES ValueError on empty/garbage input, so sorting a merged feed pool
    without this helper throws TypeError after all the network work is done.
    """
    if not s:
        return None
    s = s.strip()
    try:
        d = parsedate_to_datetime(s)
    except (ValueError, TypeError, OverflowError):
        try:
            d = datetime.fromisoformat(s.replace("Z", "+00:00"))
        except (ValueError, TypeError):
            return None
    if d.tzinfo is None:
        d = d.replace(tzinfo=timezone.utc)
    try:
        return d.astimezone(timezone.utc)
    except (ValueError, OverflowError):
        return None          # year 1 or 9999 with an offset


_ENTITY = re.compile(rb"&(?!#|amp;|lt;|gt;|quot;|apos;)([A-Za-z][A-Za-z0-9]{1,31});")


_XML_ESCAPES = ((b"&", b"&amp;"), (b"<", b"&lt;"), (b">", b"&gt;"),
                (b'"', b"&quot;"), (b"'", b"&#39;"))


def xml_safe(b: bytes) -> bytes:
    """Resolve undefined HTML entities before ElementTree sees them.

    A single `&nbsp;` raises 'undefined entity' and loses the entire feed.

    Re-escape whatever comes back: html.unescape also knows the uppercase
    aliases the lookahead does not exclude, and &LT; resolving to a literal <
    is the same lost feed by a different route.
    """
    def sub(m: re.Match) -> bytes:
        resolved = htmllib.unescape("&" + m.group(1).decode("ascii") + ";").encode("utf-8")
        for ch, esc in _XML_ESCAPES:
            resolved = resolved.replace(ch, esc)
        return resolved

    return _ENTITY.sub(sub, b)


def looks_like_feed(b: bytes) -> bool:
    head = b.lstrip()[:400].lower()
    return any(t in head for t in (b"<?xml", b"<rss", b"<feed", b"<rdf:rdf"))


# ------------------------------------------------------------------ feeds


@dataclass
class Item:
    title: str
    link: str
    when: datetime | None
    source: str
    key: str
    summary: str = ""      # description/abstract, cleaned; empty for most feeds


def _first_text(el, *paths) -> str:
    for p in paths:
        found = el.find(p)
        if found is not None and (found.text or "").strip():
            return found.text
    return ""


def parse_feed(body: bytes, source: str) -> list[Item]:
    """Parse RSS 2.0, Atom and RSS 1.0/RDF into a common shape."""
    if not looks_like_feed(body):
        raise FetchError("response is not a feed (HTML or portal page?)")
    try:
        root = ET.fromstring(xml_safe(body))
    except ET.ParseError as exc:
        raise FetchError(f"XML parse error: {exc}") from exc

    items = []
    nodes = (
        root.findall(".//item")
        or root.findall(f".//{_ATOM}entry")
        or root.findall(f".//{_RDF_ITEM}")
    )
    for node in nodes:
        title = clean_text(_first_text(node, "title", f"{_ATOM}title", f"{_RDF}title"), 200)

        link = _first_text(node, "link", f"{_RDF}link").strip()
        if not link:
            # Atom puts the URL in an attribute, not in text.
            for ln in node.findall(f"{_ATOM}link"):
                rel = ln.get("rel", "alternate")
                if rel == "alternate" and ln.get("href"):
                    link = ln.get("href", "")
                    break
            if not link:
                ln = node.find(f"{_ATOM}link")
                link = (ln.get("href") if ln is not None else "") or ""

        when = parse_when(
            _first_text(node, "pubDate", "published", f"{_ATOM}published", f"{_ATOM}updated", "updated")
            or _first_text(node, "{http://purl.org/dc/elements/1.1/}date")
        )
        if not title or not link:
            continue
        summary = clean_text(
            _first_text(node, "description", f"{_ATOM}summary", f"{_RDF}description",
                        "{http://purl.org/rss/1.0/modules/content/}encoded"),
            420,
        )
        # Strip feed tracking params (?at_medium=RSS&at_campaign=rss) from the
        # link we actually show, not just from the dedupe key.
        items.append(
            Item(title=title, link=normalise_link(link), when=when, source=source,
                 key=item_key(node, link), summary=summary)
        )
    return items


_TRACKING = re.compile(r"^(utm_|at_medium|at_campaign|at_custom|traffic_source|CMP|ns_)", re.I)


def urlsplit_host(link: str) -> str:
    """Bare hostname for display ('zed.dev'), empty on anything unparsable."""
    try:
        host = urllib.parse.urlsplit(link).netloc.lower()
    except ValueError:
        return ""
    return host[4:] if host.startswith("www.") else host


def normalise_link(link: str) -> str:
    try:
        u = urllib.parse.urlsplit(link)
    except ValueError:
        return link
    # Pieces are dropped whole, never re-encoded: '?12345' has no '=' to keep.
    q = "&".join(p for p in u.query.split("&")
                 if p and not _TRACKING.match(urllib.parse.unquote_plus(p.split("=", 1)[0])))
    return urllib.parse.urlunsplit(("https", u.netloc.lower(), u.path.rstrip("/"), q, ""))


def item_key(node, link: str) -> str:
    guid = node.find("guid")
    if guid is not None and (guid.text or "").strip() and guid.get("isPermaLink") != "false":
        return normalise_link(guid.text.strip())
    ident = node.find(f"{_ATOM}id")
    if ident is not None and (ident.text or "").strip():
        return ident.text.strip()
    return normalise_link(link)


_STOP = {"the", "a", "an", "of", "to", "in", "on", "for", "and", "as", "at", "is", "by", "with", "after"}


def title_fingerprint(title: str) -> str:
    """For cross-source dedupe. URL dedupe fails: the BBC appends tracking
    params and Google News wraps publisher links in a redirect."""
    words = re.findall(r"[a-z0-9]+", title.lower())
    return " ".join(sorted(w for w in words if w not in _STOP and len(w) > 2)[:8])
