//! Renderizar direto no vetor de pixels que volta para a interface,
//! sem a cópia da superfície no fim.
//!
//! Antes, cada render criava uma `ImageSurface` própria e depois
//! copiava os pixels para um `Vec` (`surface.data().to_vec()`): no
//! pico, a página existia duas vezes — numa página no teto de
//! memória, o dobro do teto. Aqui a superfície Cairo desenha sobre
//! o próprio vetor que será entregue; terminando o desenho, a
//! superfície morre e o vetor segue, sem cópia nenhuma.

use gtk4::cairo::{Context, Format, ImageSurface};

/// Desenha com Cairo num vetor ARGB32 novo de `width` × `height` e
/// devolve (stride, pixels). O fundo é responsabilidade de quem
/// desenha (as páginas pintam branco antes, como sempre).
pub(crate) fn render_to_pixels(
    width: i32,
    height: i32,
    draw: impl FnOnce(&Context) -> Result<(), String>,
) -> Result<(i32, Vec<u8>), String> {
    if width <= 0 || height <= 0 {
        return Err("A página do PDF tem dimensões inválidas.".to_string());
    }
    let stride = Format::ARgb32
        .stride_for_width(width as u32)
        .map_err(|error| error.to_string())?;
    let bytes = (stride as usize)
        .checked_mul(height as usize)
        .ok_or_else(|| "As dimensões da página excedem os limites suportados.".to_string())?;
    let mut pixels = vec![0u8; bytes];
    {
        // SAFETY: o vetor tem exatamente stride × height bytes,
        // vive mais que a superfície (criada e destruída neste
        // bloco) e ninguém mais encosta nele enquanto a superfície
        // existe. O contexto morre antes da superfície, e a
        // superfície é finalizada (flush) antes de o vetor ser
        // lido por quem chamou.
        let surface = unsafe {
            ImageSurface::create_for_data_unsafe(
                pixels.as_mut_ptr(),
                Format::ARgb32,
                width,
                height,
                stride,
            )
        }
        .map_err(|error| error.to_string())?;
        let context = Context::new(&surface).map_err(|error| error.to_string())?;
        let result = draw(&context);
        drop(context);
        surface.flush();
        result?;
        // A superfície morre aqui, antes de o vetor ser entregue.
    }
    Ok((stride, pixels))
}

#[cfg(test)]
mod tests {
    use super::render_to_pixels;

    #[test]
    fn pixels_come_back_without_a_surface_copy() {
        let (stride, pixels) = render_to_pixels(4, 3, |context| {
            context.set_source_rgb(1.0, 0.0, 0.0);
            context.paint().map_err(|error| error.to_string())
        })
        .expect("render");
        assert_eq!(stride, 16);
        assert_eq!(pixels.len(), 16 * 3);
        // ARGB32 little-endian: BGRA pré-multiplicado, vermelho cheio.
        assert_eq!(&pixels[0..4], &[0, 0, 255, 255]);
        assert!(render_to_pixels(0, 3, |_| Ok(())).is_err());
    }
}
