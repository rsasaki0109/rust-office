use super::*;
use std::io::Write;

const NS: &str = r#"xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships" xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main" xmlns:c="http://schemas.openxmlformats.org/drawingml/2006/chart""#;
const RELS: &str = r#"xmlns="http://schemas.openxmlformats.org/package/2006/relationships""#;
const R: &str = "http://schemas.openxmlformats.org/officeDocument/2006/relationships";

fn png() -> Vec<u8> {
    let image = image::RgbaImage::from_pixel(2, 2, image::Rgba([200, 10, 10, 255]));
    let mut out = Cursor::new(Vec::new());
    image::DynamicImage::ImageRgba8(image)
        .write_to(&mut out, image::ImageFormat::Png)
        .unwrap();
    out.into_inner()
}

/// A one-slide deck with a layout and master; `size` is (cx, cy) in EMU.
fn deck(slide: &str, slide_rels: &str, size: (i64, i64), extra: &[(&str, Vec<u8>)]) -> Vec<u8> {
    let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
    let options = zip::write::FileOptions::default();
    let mut add = |name: &str, data: &[u8]| {
        zip.start_file(name, options).unwrap();
        zip.write_all(data).unwrap();
    };
    add(
        "ppt/presentation.xml",
        format!(
            r#"<p:presentation {NS}><p:sldIdLst><p:sldId id="256" r:id="rId1"/></p:sldIdLst><p:sldSz cx="{}" cy="{}"/></p:presentation>"#,
            size.0, size.1
        )
        .as_bytes(),
    );
    add(
        "ppt/_rels/presentation.xml.rels",
        format!(r#"<Relationships {RELS}><Relationship Id="rId1" Type="{R}/slide" Target="slides/slide1.xml"/><Relationship Id="rId9" Type="{R}/theme" Target="theme/theme1.xml"/></Relationships>"#).as_bytes(),
    );
    add(
        "ppt/theme/theme1.xml",
        format!(r#"<a:theme {NS}><a:themeElements><a:clrScheme name="t"><a:dk1><a:sysClr val="windowText" lastClr="000000"/></a:dk1><a:lt1><a:srgbClr val="FFFFFF"/></a:lt1><a:accent1><a:srgbClr val="4472C4"/></a:accent1><a:accent2><a:srgbClr val="ED7D31"/></a:accent2></a:clrScheme></a:themeElements></a:theme>"#).as_bytes(),
    );
    add(
        "ppt/slides/_rels/slide1.xml.rels",
        format!(r#"<Relationships {RELS}><Relationship Id="rLayout" Type="{R}/slideLayout" Target="../slideLayouts/slideLayout1.xml"/>{slide_rels}</Relationships>"#).as_bytes(),
    );
    add("ppt/slides/slide1.xml", slide.as_bytes());
    add(
        "ppt/slideLayouts/_rels/slideLayout1.xml.rels",
        format!(r#"<Relationships {RELS}><Relationship Id="rId1" Type="{R}/slideMaster" Target="../slideMasters/slideMaster1.xml"/></Relationships>"#).as_bytes(),
    );
    add(
        "ppt/slideLayouts/slideLayout1.xml",
        format!(r#"<p:sldLayout {NS}><p:cSld><p:spTree>
          <p:sp><p:nvSpPr><p:cNvPr id="2" name="Title"/><p:cNvSpPr/><p:nvPr><p:ph type="title"/></p:nvPr></p:nvSpPr>
            <p:spPr><a:xfrm><a:off x="1270000" y="635000"/><a:ext cx="6350000" cy="1270000"/></a:xfrm></p:spPr>
            <p:txBody><a:bodyPr anchor="ctr"/><a:lstStyle><a:lvl1pPr algn="ctr"><a:defRPr sz="4000"/></a:lvl1pPr></a:lstStyle><a:p><a:r><a:t>Click to edit</a:t></a:r></a:p></p:txBody></p:sp>
          </p:spTree></p:cSld></p:sldLayout>"#).as_bytes(),
    );
    add(
        "ppt/slideMasters/slideMaster1.xml",
        format!(r#"<p:sldMaster {NS}><p:cSld><p:bg><p:bgPr><a:solidFill><a:srgbClr val="FAFAF0"/></a:solidFill></p:bgPr></p:bg><p:spTree>
          <p:sp><p:nvSpPr><p:cNvPr id="5" name="Band"/><p:cNvSpPr/><p:nvPr/></p:nvSpPr>
            <p:spPr><a:xfrm><a:off x="0" y="0"/><a:ext cx="127000" cy="127000"/></a:xfrm><a:prstGeom prst="rect"/><a:solidFill><a:schemeClr val="accent2"/></a:solidFill></p:spPr></p:sp>
          </p:spTree></p:cSld>
          <p:txStyles><p:titleStyle><a:lvl1pPr><a:defRPr sz="4400"><a:solidFill><a:schemeClr val="tx1"/></a:solidFill></a:defRPr></a:lvl1pPr></p:titleStyle>
          <p:bodyStyle><a:lvl1pPr marL="228600" indent="-228600"><a:buChar char="•"/><a:defRPr sz="2800"/></a:lvl1pPr><a:lvl2pPr marL="685800" indent="-228600"><a:buChar char="–"/><a:defRPr sz="2400"/></a:lvl2pPr></p:bodyStyle></p:txStyles></p:sldMaster>"#).as_bytes(),
    );
    for (name, data) in extra {
        add(name, data);
    }
    zip.finish().unwrap().into_inner()
}

fn slide(body: &str) -> String {
    format!(
        r#"<p:sld {NS}><p:cSld><p:spTree><p:nvGrpSpPr/><p:grpSpPr/>{body}</p:spTree></p:cSld></p:sld>"#
    )
}

fn shapes(deck: &ViewDeck) -> Vec<&ShapeElement> {
    deck.slides[0]
        .elements
        .iter()
        .filter_map(|e| match e {
            Element::Shape(s) => Some(s),
            _ => None,
        })
        .collect()
}

#[test]
fn placeholders_inherit_layout_geometry_alignment_and_master_styles() {
    let body = slide(
        r#"<p:sp><p:nvSpPr><p:cNvPr id="2" name="T"/><p:cNvSpPr/><p:nvPr><p:ph type="title"/></p:nvPr></p:nvSpPr><p:spPr/>
           <p:txBody><a:bodyPr/><a:p><a:r><a:rPr lang="ja" b="1"/><a:t>Hello</a:t></a:r><a:r><a:rPr i="1"><a:solidFill><a:srgbClr val="FF0000"/></a:solidFill></a:rPr><a:t> world</a:t></a:r></a:p></p:txBody></p:sp>
         <p:sp><p:nvSpPr><p:cNvPr id="3" name="B"/><p:cNvSpPr/><p:nvPr><p:ph idx="1"/></p:nvPr></p:nvSpPr>
           <p:spPr><a:xfrm><a:off x="1270000" y="2540000"/><a:ext cx="6350000" cy="2540000"/></a:xfrm></p:spPr>
           <p:txBody><a:bodyPr><a:normAutofit fontScale="50000"/></a:bodyPr><a:p><a:r><a:t>One</a:t></a:r></a:p><a:p><a:pPr lvl="1"/><a:r><a:t>Two</a:t></a:r></a:p><a:p><a:pPr><a:buAutoNum type="arabicPeriod"/></a:pPr><a:r><a:t>Num</a:t></a:r></a:p><a:p><a:pPr><a:buAutoNum type="arabicPeriod"/></a:pPr><a:r><a:t>Num2</a:t></a:r></a:p></p:txBody></p:sp>"#,
    );
    // 4:3 deck: 10 x 7.5 inches.
    let deck = load_pptx_bytes_for_viewing(&deck(&body, "", (9_144_000, 6_858_000), &[])).unwrap();
    assert_eq!((deck.width_pt, deck.height_pt), (720.0, 540.0));
    assert_eq!(deck.slides[0].background, Some([0xFA, 0xFA, 0xF0]));
    let shapes = shapes(&deck);
    // Master decoration first, using a theme colour.
    assert_eq!(shapes[0].fill, Some([0xED, 0x7D, 0x31]));
    assert!(shapes[0].text.is_none());

    let title = shapes[1];
    assert_eq!(title.rect, PtRect::new(100.0, 50.0, 500.0, 100.0));
    let text = title.text.as_ref().unwrap();
    assert_eq!(text.anchor, Anchor::Middle);
    let p = &text.paragraphs[0];
    assert_eq!(p.align, Align::Center);
    assert_eq!(
        p.runs[0].size_pt, 40.0,
        "layout lstStyle beats master titleStyle"
    );
    assert!(p.runs[0].bold && !p.runs[0].italic);
    assert_eq!(p.runs[0].color, [0, 0, 0]);
    assert!(p.runs[1].italic);
    assert_eq!(p.runs[1].color, [255, 0, 0]);
    assert_eq!(p.bullet, None, "titles have no bullets");

    let body = shapes[2].text.as_ref().unwrap();
    let bullets: Vec<_> = body
        .paragraphs
        .iter()
        .map(|p| p.bullet.as_deref())
        .collect();
    assert_eq!(bullets, [Some("•"), Some("–"), Some("1."), Some("2.")]);
    assert_eq!(
        body.paragraphs[0].runs[0].size_pt, 14.0,
        "28pt at 50% autofit"
    );
    assert_eq!(body.paragraphs[1].indent_pt, 54.0);
    assert_eq!(body.paragraphs[1].first_line_pt, -18.0);
}

#[test]
fn pictures_groups_connectors_and_tables_are_kept() {
    let body = slide(
        r#"<p:pic><p:nvPicPr><p:cNvPr id="3" name="Picture"/><p:cNvPicPr/><p:nvPr/></p:nvPicPr>
             <p:blipFill><a:blip r:embed="rImg"/><a:srcRect l="10000" r="20000"/><a:stretch><a:fillRect/></a:stretch></p:blipFill>
             <p:spPr><a:xfrm rot="5400000"><a:off x="6096000" y="3429000"/><a:ext cx="3048000" cy="1714500"/></a:xfrm></p:spPr></p:pic>
           <p:grpSp><p:nvGrpSpPr/><p:grpSpPr><a:xfrm><a:off x="1000000" y="1000000"/><a:ext cx="2000000" cy="2000000"/><a:chOff x="0" y="0"/><a:chExt cx="1000000" cy="1000000"/></a:xfrm></p:grpSpPr>
             <p:sp><p:nvSpPr><p:cNvPr id="4" name="Star"/><p:cNvSpPr/><p:nvPr/></p:nvSpPr>
               <p:spPr><a:xfrm><a:off x="0" y="0"/><a:ext cx="500000" cy="500000"/></a:xfrm><a:prstGeom prst="star5"/><a:solidFill><a:schemeClr val="accent1"><a:lumMod val="50000"/></a:schemeClr></a:solidFill><a:ln w="25400"><a:solidFill><a:srgbClr val="00FF00"/></a:solidFill></a:ln></p:spPr></p:sp></p:grpSp>
           <p:cxnSp><p:nvCxnSpPr/><p:spPr><a:xfrm flipH="1"><a:off x="0" y="0"/><a:ext cx="1270000" cy="635000"/></a:xfrm><a:prstGeom prst="straightConnector1"/><a:ln w="12700"><a:solidFill><a:srgbClr val="0000FF"/></a:solidFill><a:tailEnd type="triangle"/></a:ln></p:spPr></p:cxnSp>
           <p:graphicFrame><p:nvGraphicFramePr/><p:xfrm><a:off x="0" y="5000000"/><a:ext cx="2540000" cy="1000000"/></p:xfrm>
             <a:graphic><a:graphicData uri="http://schemas.openxmlformats.org/drawingml/2006/table"><a:tbl><a:tblPr firstRow="1" bandRow="1"><a:tableStyleId>{X}</a:tableStyleId></a:tblPr>
               <a:tblGrid><a:gridCol w="1270000"/><a:gridCol w="1270000"/></a:tblGrid>
               <a:tr h="370840"><a:tc gridSpan="2"><a:txBody><a:bodyPr/><a:p><a:pPr algn="ctr"/><a:r><a:t>Head</a:t></a:r></a:p></a:txBody></a:tc><a:tc hMerge="1"><a:txBody><a:bodyPr/><a:p/></a:txBody></a:tc></a:tr>
               <a:tr h="370840"><a:tc><a:txBody><a:bodyPr/><a:p><a:r><a:t>A</a:t></a:r></a:p></a:txBody><a:tcPr><a:solidFill><a:srgbClr val="FFFF00"/></a:solidFill></a:tcPr></a:tc><a:tc><a:txBody><a:bodyPr/><a:p><a:r><a:t>B</a:t></a:r></a:p></a:txBody></a:tc></a:tr>
             </a:tbl></a:graphicData></a:graphic></p:graphicFrame>"#,
    );
    let rels =
        format!(r#"<Relationship Id="rImg" Type="{R}/image" Target="../media/image1.png"/>"#);
    let bytes = deck(
        &body,
        &rels,
        (12_192_000, 6_858_000),
        &[("ppt/media/image1.png", png())],
    );
    assert!(
        crate::load_pptx_bytes(&bytes).is_err(),
        "strict reader rejects pictures"
    );
    let deck = load_pptx_bytes_for_viewing(&bytes).unwrap();
    let elements = &deck.slides[0].elements;

    let picture = elements
        .iter()
        .find_map(|e| match e {
            Element::Picture(p) => Some(p),
            _ => None,
        })
        .expect("picture");
    assert_eq!(picture.rotation, 90.0);
    assert_eq!(picture.crop, [0.1, 0.0, 0.8, 1.0]);
    assert_eq!(picture.rect, PtRect::new(480.0, 270.0, 240.0, 135.0));

    let star = shapes(&deck)
        .into_iter()
        .find(|s| s.geometry == Geometry::Star5)
        .expect("grouped star");
    // Group doubles child sizes and offsets them by 1,000,000 EMU.
    assert!((star.rect.x - 1_000_000.0 / 12_700.0).abs() < 1e-3);
    assert!((star.rect.w - 1_000_000.0 / 12_700.0).abs() < 1e-3);
    let fill = star.fill.unwrap();
    assert!(
        fill[2] < 0xC4 && fill[2] > 0x40,
        "lumMod darkens accent1: {fill:?}"
    );
    assert_eq!(star.stroke.unwrap().color, [0, 255, 0]);
    assert_eq!(star.stroke.unwrap().width_pt, 4.0, "2pt line in a 2x group");

    let line = elements
        .iter()
        .find_map(|e| match e {
            Element::Line(l) => Some(l),
            _ => None,
        })
        .expect("connector");
    assert_eq!((line.from, line.to), ((100.0, 0.0), (0.0, 50.0)));
    assert!(line.tail_arrow && !line.head_arrow);

    let table = elements
        .iter()
        .find_map(|e| match e {
            Element::Table(t) => Some(t),
            _ => None,
        })
        .expect("table");
    assert_eq!(table.col_widths, [100.0, 100.0]);
    assert_eq!(table.rows[0][0].col_span, 2);
    assert_eq!(table.rows[0][1].col_span, 0);
    assert_eq!(
        table.rows[0][0].fill,
        Some([0x44, 0x72, 0xC4]),
        "styled header row"
    );
    let head = &table.rows[0][0].text.paragraphs[0];
    assert_eq!(head.align, Align::Center);
    assert_eq!(head.runs[0].color, [255, 255, 255]);
    assert!(head.runs[0].bold);
    assert_eq!(
        table.rows[1][0].fill,
        Some([255, 255, 0]),
        "explicit cell fill wins"
    );
    assert!(table.rows[1][1].fill.is_some(), "banded row");
}

#[test]
fn charts_are_read_from_their_parts() {
    let body = slide(
        r#"<p:graphicFrame><p:nvGraphicFramePr/><p:xfrm><a:off x="0" y="0"/><a:ext cx="6350000" cy="3810000"/></p:xfrm>
             <a:graphic><a:graphicData uri="http://schemas.openxmlformats.org/drawingml/2006/chart"><c:chart r:id="rChart"/></a:graphicData></a:graphic></p:graphicFrame>"#,
    );
    let chart = format!(
        r#"<c:chartSpace {NS}><c:chart><c:title><c:tx><c:rich><a:p><a:r><a:t>Sales</a:t></a:r></a:p></c:rich></c:tx></c:title>
          <c:plotArea><c:barChart><c:barDir val="col"/><c:grouping val="clustered"/>
            <c:ser><c:idx val="0"/><c:tx><c:strRef><c:strCache><c:pt idx="0"><c:v>2025</c:v></c:pt></c:strCache></c:strRef></c:tx>
              <c:cat><c:strRef><c:strCache><c:ptCount val="3"/><c:pt idx="0"><c:v>A</c:v></c:pt><c:pt idx="1"><c:v>B</c:v></c:pt><c:pt idx="2"><c:v>C</c:v></c:pt></c:strCache></c:strRef></c:cat>
              <c:val><c:numRef><c:numCache><c:ptCount val="3"/><c:pt idx="0"><c:v>1.5</c:v></c:pt><c:pt idx="2"><c:v>3</c:v></c:pt></c:numCache></c:numRef></c:val></c:ser>
            <c:ser><c:idx val="1"/><c:spPr><a:solidFill><a:srgbClr val="112233"/></a:solidFill></c:spPr>
              <c:val><c:numLit><c:ptCount val="3"/><c:pt idx="0"><c:v>2</c:v></c:pt><c:pt idx="1"><c:v>4</c:v></c:pt><c:pt idx="2"><c:v>6</c:v></c:pt></c:numLit></c:val></c:ser>
          </c:barChart></c:plotArea><c:legend/></c:chart></c:chartSpace>"#
    );
    let rels =
        format!(r#"<Relationship Id="rChart" Type="{R}/chart" Target="../charts/chart1.xml"/>"#);
    let deck = load_pptx_bytes_for_viewing(&deck(
        &body,
        &rels,
        (12_192_000, 6_858_000),
        &[("ppt/charts/chart1.xml", chart.into_bytes())],
    ))
    .unwrap();
    let chart = deck.slides[0]
        .elements
        .iter()
        .find_map(|e| match e {
            Element::Chart(c) => Some(c),
            _ => None,
        })
        .unwrap_or_else(|| panic!("chart expected: {:?}", deck.warnings));
    assert_eq!(chart.kind, ChartKind::Column);
    assert_eq!(chart.title.as_deref(), Some("Sales"));
    assert_eq!(chart.categories, ["A", "B", "C"]);
    assert_eq!(chart.series[0].name, "2025");
    assert_eq!(chart.series[0].values, [Some(1.5), None, Some(3.0)]);
    assert_eq!(chart.series[0].color, [0x44, 0x72, 0xC4], "theme accent1");
    assert_eq!(chart.series[1].color, [0x11, 0x22, 0x33]);
    assert!(chart.show_legend);
}

#[test]
fn smartart_uses_the_saved_drawing() {
    let body = slide(
        r#"<p:graphicFrame><p:nvGraphicFramePr/><p:xfrm><a:off x="1270000" y="1270000"/><a:ext cx="2540000" cy="2540000"/></p:xfrm>
             <a:graphic><a:graphicData uri="http://schemas.openxmlformats.org/drawingml/2006/diagram"><dgm:relIds xmlns:dgm="http://schemas.openxmlformats.org/drawingml/2006/diagram" r:dm="rData" r:lo="rLo" r:qs="rQs" r:cs="rCs"/></a:graphicData></a:graphic></p:graphicFrame>"#,
    );
    let data = r#"<dgm:dataModel xmlns:dgm="d" xmlns:dsp="s"><dgm:extLst><a:ext xmlns:a="a"><dsp:dataModelExt relId="rDraw"/></a:ext></dgm:extLst></dgm:dataModel>"#;
    let drawing = format!(
        r#"<dsp:drawing xmlns:dsp="http://schemas.microsoft.com/office/drawing/2008/diagram" {NS}><dsp:spTree><dsp:nvGrpSpPr/><dsp:grpSpPr/>
          <dsp:sp><dsp:nvSpPr><dsp:cNvPr id="0" name=""/><dsp:cNvSpPr/></dsp:nvSpPr><dsp:spPr><a:xfrm><a:off x="0" y="0"/><a:ext cx="1270000" cy="1270000"/></a:xfrm><a:prstGeom prst="roundRect"/><a:solidFill><a:srgbClr val="336699"/></a:solidFill></dsp:spPr>
            <dsp:txBody><a:bodyPr anchor="ctr"/><a:p><a:pPr algn="ctr"/><a:r><a:rPr sz="1800"/><a:t>Step 1</a:t></a:r></a:p></dsp:txBody>
            <dsp:txXfrm><a:off x="0" y="0"/><a:ext cx="1270000" cy="1270000"/></dsp:txXfrm></dsp:sp>
        </dsp:spTree></dsp:drawing>"#
    );
    let rels = format!(
        r#"<Relationship Id="rData" Type="{R}/diagramData" Target="../diagrams/data1.xml"/><Relationship Id="rDraw" Type="http://schemas.microsoft.com/office/2007/relationships/diagramDrawing" Target="../diagrams/drawing1.xml"/>"#
    );
    let deck = load_pptx_bytes_for_viewing(&deck(
        &body,
        &rels,
        (12_192_000, 6_858_000),
        &[
            ("ppt/diagrams/data1.xml", data.as_bytes().to_vec()),
            ("ppt/diagrams/drawing1.xml", drawing.into_bytes()),
        ],
    ))
    .unwrap();
    let shapes = shapes(&deck);
    let box_ = shapes
        .iter()
        .find(|s| s.geometry == Geometry::RoundRect)
        .expect("SmartArt box");
    assert_eq!(box_.rect, PtRect::new(100.0, 100.0, 100.0, 100.0));
    assert_eq!(box_.fill, Some([0x33, 0x66, 0x99]));
    let label = shapes
        .iter()
        .find_map(|s| s.text.as_ref())
        .expect("SmartArt text");
    assert_eq!(label.plain_text(), "Step 1");
}

#[test]
fn unsupported_pictures_and_charts_become_warnings() {
    let body = slide(
        r#"<p:pic><p:nvPicPr><p:cNvPr id="3" name="Picture"/><p:cNvPicPr/><p:nvPr/></p:nvPicPr>
             <p:blipFill><a:blip r:embed="rImg"/></p:blipFill>
             <p:spPr><a:xfrm><a:off x="0" y="0"/><a:ext cx="100" cy="100"/></a:xfrm></p:spPr></p:pic>
           <p:pic><p:nvPicPr><p:cNvPr id="4" name="Vector"/><p:cNvPicPr/><p:nvPr/></p:nvPicPr>
             <p:blipFill><a:blip r:embed="rEmf"/></p:blipFill>
             <p:spPr><a:xfrm><a:off x="0" y="0"/><a:ext cx="100" cy="100"/></a:xfrm></p:spPr></p:pic>
           <p:graphicFrame><p:nvGraphicFramePr/><p:xfrm><a:off x="0" y="0"/><a:ext cx="100" cy="100"/></p:xfrm>
             <a:graphic><a:graphicData uri="http://schemas.openxmlformats.org/drawingml/2006/chart"><c:chart r:id="rMissing"/></a:graphicData></a:graphic></p:graphicFrame>"#,
    );
    let rels = format!(
        r#"<Relationship Id="rImg" Type="{R}/image" Target="../media/image1.png"/><Relationship Id="rEmf" Type="{R}/image" Target="../media/image2.emf"/>"#
    );
    let deck = load_pptx_bytes_for_viewing(&deck(
        &body,
        &rels,
        (12_192_000, 6_858_000),
        &[
            ("ppt/media/image1.png", b"not an image".to_vec()),
            ("ppt/media/image2.emf", b"x".to_vec()),
        ],
    ))
    .unwrap();
    assert!(deck.slides[0]
        .elements
        .iter()
        .all(|e| matches!(e, Element::Shape(_))));
    assert_eq!(deck.warnings.len(), 3, "{:?}", deck.warnings);
}

#[test]
fn colour_transforms() {
    assert_eq!(
        hsl_to_rgb(rgb_to_hsl([0x44, 0x72, 0xC4])),
        [0x44, 0x72, 0xC4]
    );
    assert_eq!(auto_number("romanUcPeriod", 4), "IV.");
    assert_eq!(auto_number("alphaLcParenR", 28), "bb)");
}

#[test]
fn rust_office_exports_render_without_warnings() {
    let mut presentation = crate::Presentation::demo();
    presentation.slides[0]
        .objects
        .push(crate::SlideObject::shape(crate::ShapeKind::Ellipse));
    let bytes = crate::write_pptx_bytes(&presentation).unwrap();
    let deck = load_pptx_bytes_for_viewing(&bytes).unwrap();
    assert!(deck.warnings.is_empty(), "{:?}", deck.warnings);
    assert_eq!(deck.slides.len(), presentation.slides.len());
    let texts: Vec<String> = shapes(&deck)
        .iter()
        .filter_map(|s| s.text.as_ref().map(TextFrame::plain_text))
        .collect();
    assert!(
        texts.iter().any(|t| t == "rust-office Impress"),
        "{texts:?}"
    );
    assert!(shapes(&deck)
        .iter()
        .any(|s| s.geometry == Geometry::Ellipse && s.fill.is_some()));
    // Theme title size survives (the editor writes explicit run sizes).
    let title = shapes(&deck)
        .into_iter()
        .find(|s| {
            s.text
                .as_ref()
                .is_some_and(|t| t.plain_text() == "rust-office Impress")
        })
        .unwrap();
    let size = title.text.as_ref().unwrap().paragraphs[0].runs[0].size_pt;
    assert_eq!(size, presentation.theme.title_font_pt);
}
