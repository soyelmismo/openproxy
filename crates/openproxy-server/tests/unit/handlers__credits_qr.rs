use super::*;

const USDC: &str = "0x833589fcd6edb6e08f4c7c32d4f71b54bda02913";
const COLLECTOR: &str = "0x12c7ab78f21ba0253a21d34a0151d44ddb824950";

#[test]
fn renders_a_transparent_svg_with_dots_and_square_finders() {
    let qr = render(
        "ethereum:0xabc@8453/transfer?address=0xdef&uint256=123",
        "#e91d2a",
    )
    .expect("render");
    assert!(qr.svg.starts_with("<svg"));
    assert!(qr.svg.ends_with("</svg>"));
    assert!(
        !qr.svg.contains("<rect width="),
        "no background rect: the SVG is transparent"
    );
    assert!(qr.svg.contains("rx=\"0.3\""), "data dots are rounded");
    assert!(qr.svg.contains("#e91d2a"), "accent colour applied");
    assert!(qr.svg.contains("rx=\"1\""), "finder rings are soft squares");
    assert!(qr.modules >= 21);
    assert!(qr.payload_len > 0);
}

#[test]
fn longer_payloads_use_a_denser_matrix() {
    let short = render("a", "#e91d2a").expect("short");
    let long = render(&"x".repeat(300), "#e91d2a").expect("long");
    assert!(
        long.modules > short.modules,
        "denser payload, denser matrix"
    );
}

#[test]
fn a_realistic_checkout_payload_stays_scannable() {
    // The worst real payload: full ERC-681 with a jittered micro amount.
    // At EC level M it must land in a matrix a phone camera reads off a
    // 240 px panel without pinching to zoom (≤ 53 modules ≈ 4.5 px/module).
    let uri = eip681_usdc(8453, USDC, COLLECTOR, 5_004_103);
    let qr = render(&uri, "#e91d2a").expect("real payload encodes");
    assert!(
        qr.modules <= 53,
        "keeps scanning density sane, got {}",
        qr.modules
    );
}

#[test]
fn eip681_carries_token_chain_recipient_and_exact_amount() {
    let uri = eip681_usdc(8453, USDC, COLLECTOR, 10_987_654);
    assert!(
        uri.starts_with("ethereum:0x833589fcd6edb6e08f4c7c32d4f71b54bda02913@8453/transfer"),
        "got {uri}"
    );
    assert!(uri.contains("address=0x12c7ab78f21ba0253a21d34a0151d44ddb824950"));
    assert!(uri.contains("uint256=10987654"), "micro units are exact");
    assert!(!uri.contains("amount="), "no non-standard params");
}

/// El checkout envía el QR CLÁSICO (blanco/negro, cuadrados afilados):
/// la variante estilizada claro-sobre-oscuro no la escaneaban los móviles
/// ni MetaMask la abría. Mismo payload, misma densidad que `render`.
#[test]
fn sec_37c5309c() {
    let uri = eip681_usdc(8453, USDC, COLLECTOR, 5_004_103);
    let qr = render_classic(&uri).expect("classic render");
    assert!(
        qr.svg.contains(r##"fill="#ffffff""##),
        "fondo blanco sólido"
    );
    assert!(qr.svg.contains(r##"fill="#000000""##), "módulos negros");
    assert!(
        !qr.svg.contains("rx="),
        "sin esquinas redondeadas: cuadrados afilados"
    );
    let styled = render(&uri, "#e91d2a").expect("styled render");
    assert_eq!(qr.modules, styled.modules, "misma matriz");
    assert!(
        qr.modules <= 53,
        "densidad de escaneo intacta, got {}",
        qr.modules
    );
}
