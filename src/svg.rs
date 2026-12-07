use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use resvg::{tiny_skia as rtiny, usvg};

/// SVG ya dibujado a píxeles (RGBA premultiplicado).
pub struct Raster {
    pub w: u32,
    pub h: u32,
    pub data: Vec<u8>,
}

// Cachés (todo ocurre en el hilo principal).
thread_local! {
    static TREES: RefCell<HashMap<PathBuf, Option<Rc<usvg::Tree>>>> = RefCell::new(HashMap::new());
    static RASTERS: RefCell<HashMap<(PathBuf, u32, u32), Option<Rc<Raster>>>> = RefCell::new(HashMap::new());
}

/// Vacía las cachés (por ejemplo, al recargar la configuración).
pub fn clear_cache() {
    TREES.with(|cache| cache.borrow_mut().clear());
    RASTERS.with(|cache| cache.borrow_mut().clear());
}

fn tree(path: &Path) -> Option<Rc<usvg::Tree>> {
    TREES.with(|cache| {
        if let Some(tree) = cache.borrow().get(path) {
            return tree.clone();
        }

        let parsed = std::fs::read(path)
            .map_err(|error| error.to_string())
            .and_then(|data| {
                usvg::Tree::from_data(&data, &usvg::Options::default())
                    .map_err(|error| error.to_string())
            });

        let parsed = match parsed {
            Ok(tree) => Some(Rc::new(tree)),
            Err(error) => {
                eprintln!("[revelation] SVG {}: {error}", path.display());
                None
            }
        };

        cache
            .borrow_mut()
            .insert(path.to_path_buf(), parsed.clone());
        parsed
    })
}

/// Calcula el tamaño final manteniendo la proporción cuando solo se indica
/// uno de los dos lados.
pub fn size_for(path: &Path, width: Option<f32>, height: Option<f32>) -> (f32, f32) {
    let Some(tree) = tree(path) else {
        return (width.unwrap_or(0.0), height.unwrap_or(0.0));
    };

    let size = tree.size();
    let (intrinsic_width, intrinsic_height) = (size.width(), size.height());

    match (width, height) {
        (Some(width), Some(height)) => (width, height),
        (Some(width), None) if intrinsic_width > 0.0 => {
            (width, width * intrinsic_height / intrinsic_width)
        }
        (None, Some(height)) if intrinsic_height > 0.0 => {
            (height * intrinsic_width / intrinsic_height, height)
        }
        (Some(width), None) => (width, 0.0),
        (None, Some(height)) => (0.0, height),
        (None, None) => (intrinsic_width, intrinsic_height),
    }
}

fn render(tree: &usvg::Tree, width: u32, height: u32) -> Option<Vec<u8>> {
    if width == 0 || height == 0 {
        return None;
    }

    let mut pixmap = rtiny::Pixmap::new(width, height)?;
    let size = tree.size();

    if size.width() <= 0.0 || size.height() <= 0.0 {
        return None;
    }

    let transform =
        rtiny::Transform::from_scale(width as f32 / size.width(), height as f32 / size.height());

    resvg::render(tree, transform, &mut pixmap.as_mut());
    Some(pixmap.data().to_vec())
}

/// Rasteriza un SVG al tamaño solicitado y reutiliza el resultado en caché.
pub fn raster(path: &Path, width: u32, height: u32) -> Option<Rc<Raster>> {
    let key = (path.to_path_buf(), width, height);

    RASTERS.with(|cache| {
        if let Some(raster) = cache.borrow().get(&key) {
            return raster.clone();
        }

        let raster = tree(path)
            .and_then(|tree| render(&tree, width, height))
            .map(|data| {
                Rc::new(Raster {
                    w: width,
                    h: height,
                    data,
                })
            });

        cache.borrow_mut().insert(key, raster.clone());
        raster
    })
}

/// Pinta el raster sobre el pixmap en (x, y). Con tint, conserva la
/// transparencia original y aplica un único color.
pub fn blit(pm: &mut tiny_skia::Pixmap, raster: &Raster, x: i32, y: i32, tint: Option<[u8; 4]>) {
    let pixmap_width = pm.width() as i32;
    let pixmap_height = pm.height() as i32;
    let destination = pm.data_mut();

    for row in 0..raster.h as i32 {
        let py = y + row;
        if py < 0 || py >= pixmap_height {
            continue;
        }

        for column in 0..raster.w as i32 {
            let px = x + column;
            if px < 0 || px >= pixmap_width {
                continue;
            }

            let source_index = ((row as u32 * raster.w + column as u32) * 4) as usize;
            let (mut red, mut green, mut blue, mut alpha) = (
                raster.data[source_index] as u32,
                raster.data[source_index + 1] as u32,
                raster.data[source_index + 2] as u32,
                raster.data[source_index + 3] as u32,
            );

            if alpha == 0 {
                continue;
            }

            if let Some(tint) = tint {
                alpha = alpha * tint[3] as u32 / 255;
                red = tint[0] as u32 * alpha / 255;
                green = tint[1] as u32 * alpha / 255;
                blue = tint[2] as u32 * alpha / 255;
            }

            let destination_index = ((py * pixmap_width + px) * 4) as usize;
            let inverse_alpha = 255 - alpha;

            destination[destination_index] =
                (red + destination[destination_index] as u32 * inverse_alpha / 255) as u8;
            destination[destination_index + 1] =
                (green + destination[destination_index + 1] as u32 * inverse_alpha / 255) as u8;
            destination[destination_index + 2] =
                (blue + destination[destination_index + 2] as u32 * inverse_alpha / 255) as u8;
            destination[destination_index + 3] =
                (alpha + destination[destination_index + 3] as u32 * inverse_alpha / 255) as u8;
        }
    }
}
