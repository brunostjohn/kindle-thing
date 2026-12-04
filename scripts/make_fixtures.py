from pathlib import Path
from PIL import Image, ImageDraw, ImageFont
import zipfile

root = Path(__file__).resolve().parents[1]
folder = root / "tests/fixtures/comic-pages"
folder.mkdir(parents=True, exist_ok=True)


def load_font(size: int):
    for candidate in (
        "/System/Library/Fonts/Supplemental/Arial.ttf",
        "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
        "/usr/share/fonts/truetype/liberation/LiberationSans-Regular.ttf",
        "/usr/share/fonts/TTF/DejaVuSans.ttf",
        "C:/Windows/Fonts/arial.ttf",
    ):
        if Path(candidate).is_file():
            return ImageFont.truetype(candidate, size)
    try:
        return ImageFont.load_default(size=size)
    except TypeError:
        return ImageFont.load_default()


font = load_font(70)
small = load_font(30)
for number, size in [(1, (1200, 1600)), (2, (1200, 1600)), (10, (2400, 1600))]:
    image = Image.new("RGB", size, "#f8fafc" if number == 1 else "white")
    draw = ImageDraw.Draw(image)
    draw.rectangle((80, 80, size[0] - 80, size[1] - 80), outline="#18181b", width=4)
    draw.text((140, 150), "KINDLE THING", font=font, fill="#18181b")
    draw.text((140, 270), f"Original test page {number}", font=small, fill="black")
    for row in range(12):
        draw.text((140, 420 + row * 70), f"Readable text, page order and preserved spreads. Line {row + 1}.", font=small, fill="black")
    if number == 1:
        for x, color in enumerate(["#ef4444", "#f59e0b", "#10b981", "#3b82f6", "#8b5cf6"]):
            draw.rectangle((140 + x * 175, 1320, 290 + x * 175, 1450), fill=color)
    if number > 1:
        image = image.convert("L")
    image.save(folder / f"page-{number}.jpg", quality=95, subsampling=0)

epub = root / "tests/fixtures/ordinary-book.epub"
with zipfile.ZipFile(epub, "w") as archive:
    archive.writestr("mimetype", "application/epub+zip", compress_type=zipfile.ZIP_STORED)
    archive.writestr("META-INF/container.xml", '<?xml version="1.0"?><container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container"><rootfiles><rootfile full-path="book.opf" media-type="application/oebps-package+xml"/></rootfiles></container>')
    archive.writestr("book.opf", '<?xml version="1.0"?><package xmlns="http://www.idpf.org/2007/opf" version="3.0" unique-identifier="id"><metadata xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:identifier id="id">kindle-thing-original-fixture</dc:identifier><dc:title>A Small Book for Kindle Thing</dc:title><dc:creator>Kindle Thing</dc:creator><dc:language>en</dc:language><meta property="dcterms:modified">2026-10-26T00:00:00Z</meta></metadata><manifest><item id="chapter" href="chapter.xhtml" media-type="application/xhtml+xml"/><item id="nav" href="nav.xhtml" media-type="application/xhtml+xml" properties="nav"/><item id="cover" href="cover.jpg" media-type="image/jpeg" properties="cover-image"/></manifest><spine><itemref idref="chapter"/></spine></package>')
    archive.writestr("chapter.xhtml", '<html xmlns="http://www.w3.org/1999/xhtml"><head><title>A Small Book</title></head><body><h1>A Small Book</h1><p>This is an original test book made for Kindle Thing. It checks that ordinary books remain reflowable.</p><p>Here is a second paragraph with punctuation, an em dash—and a little Polish: dzień dobry.</p></body></html>')
    archive.writestr("nav.xhtml", '<html xmlns="http://www.w3.org/1999/xhtml" xmlns:epub="http://www.idpf.org/2007/ops"><head><title>Contents</title></head><body><nav epub:type="toc"><ol><li><a href="chapter.xhtml">A Small Book</a></li></ol></nav></body></html>')
    archive.write(folder / "page-1.jpg", "cover.jpg")
print(folder)
