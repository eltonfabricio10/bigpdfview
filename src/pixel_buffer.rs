//! Renderizar direto no vetor de pixels que volta para a interface,
//! sem a cópia da superfície no fim.
//!
//! Antes, cada render criava uma `ImageSurface` própria e depois
//! copiava os pixels para um `Vec` (`surface.data().to_vec()`): no
//! pico, a página existia duas vezes — numa página no teto de
//! memória, o dobro do teto. Aqui a superfície Cairo desenha sobre
//! o próprio vetor que será entregue; terminando o desenho, a
//! superfície morre e o vetor segue, sem cópia nenhuma.

use gtk4::cairo::{Context, Filter, Format, ImageSurface};

use crate::i18n::tr;

/// Desenha com Cairo num vetor ARGB32 novo de `width` × `height` e
/// devolve (stride, pixels). O fundo é responsabilidade de quem
/// desenha (as páginas pintam branco antes, como sempre).
pub(crate) fn render_to_pixels(
    width: i32,
    height: i32,
    draw: impl FnOnce(&Context) -> Result<(), String>,
) -> Result<(i32, Vec<u8>), String> {
    if width <= 0 || height <= 0 {
        return Err(tr("This page has a size the program cannot use."));
    }
    let stride = Format::ARgb32
        .stride_for_width(width as u32)
        .map_err(|error| error.to_string())?;
    let bytes = (stride as usize)
        .checked_mul(height as usize)
        .ok_or_else(|| tr("The page dimensions exceed the supported limits."))?;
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

/// Pinta pixels ARGB32 já renderizados escalados para
/// `dst_width` × `dst_height` (unidades do contexto), com filtro
/// bom de redução. É o reuso do raster guardado: reduzir pixels
/// prontos custa milissegundos; re-renderizar a página no
/// Poppler decodifica a imagem embutida de novo (centenas de ms
/// numa página-imagem grande).
pub(crate) fn paint_scaled_pixels(
    context: &Context,
    pixels: &[u8],
    width: i32,
    height: i32,
    stride: i32,
    dst_width: f64,
    dst_height: f64,
) -> Result<(), String> {
    if width <= 0 || height <= 0 || dst_width <= 0.0 || dst_height <= 0.0 {
        return Err(tr("This page has a size the program cannot use."));
    }
    // SAFETY: a superfície empresta o vetor só durante a pintura;
    // o contexto de destino e a superfície morrem antes de o
    // vetor poder ser tocado por quem chamou.
    let surface = unsafe {
        ImageSurface::create_for_data_unsafe(
            pixels.as_ptr() as *mut u8,
            Format::ARgb32,
            width,
            height,
            stride,
        )
    }
    .map_err(|error| error.to_string())?;
    let _ = context.save();
    context.scale(dst_width / f64::from(width), dst_height / f64::from(height));
    context
        .set_source_surface(&surface, 0.0, 0.0)
        .map_err(|error| error.to_string())?;
    context.source().set_filter(Filter::Good);
    let result = context.paint().map_err(|error| error.to_string());
    let _ = context.restore();
    result
}

/// Reduz pixels prontos para `dst_width` × `dst_height`.
pub(crate) fn downscale_pixels(
    pixels: &[u8],
    width: i32,
    height: i32,
    stride: i32,
    dst_width: i32,
    dst_height: i32,
) -> Result<(i32, Vec<u8>), String> {
    render_to_pixels(dst_width, dst_height, |context| {
        paint_scaled_pixels(
            context,
            pixels,
            width,
            height,
            stride,
            f64::from(dst_width),
            f64::from(dst_height),
        )
    })
}

#[cfg(test)]
mod tests {
    use super::{downscale_pixels, render_to_pixels};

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

    #[test]
    fn downscale_keeps_the_colour() {
        let (stride, pixels) = render_to_pixels(40, 30, |context| {
            context.set_source_rgb(0.0, 0.0, 1.0);
            context.paint().map_err(|error| error.to_string())
        })
        .expect("render");
        let (small_stride, small) =
            downscale_pixels(&pixels, 40, 30, stride, 10, 8).expect("downscale");
        assert_eq!(small.len(), small_stride as usize * 8);
        // Azul cheio continua azul depois de reduzir.
        assert_eq!(&small[0..4], &[255, 0, 0, 255]);
    }
}
