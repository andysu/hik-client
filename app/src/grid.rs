//! Вибір плитки в сітці: стрілки і пошук плитки під курсором.

use hikview_render::Rect;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dir {
    Left,
    Right,
    Up,
    Down,
}

/// Наступна вибрана плитка після стрілки `dir` у сітці з `cols` стовпців і `n` плиток.
/// На краю і на порожній комірці вибір не змінюється.
pub fn step(selected: usize, n: usize, cols: usize, dir: Dir) -> usize {
    let cols = cols.max(1);
    let next = match dir {
        Dir::Left if !selected.is_multiple_of(cols) => selected - 1,
        Dir::Right if selected % cols + 1 < cols => selected + 1,
        Dir::Up if selected >= cols => selected - cols,
        Dir::Down => selected + cols,
        _ => selected,
    };
    if next < n { next } else { selected }
}

/// Плитка під точкою (у пікселях) серед перших `n` комірок.
pub fn hit(cells: &[Rect], n: usize, x: f64, y: f64) -> Option<usize> {
    cells.iter().take(n).position(|c| c.contains(x, y))
}

#[cfg(test)]
mod tests {
    use super::*;
    use hikview_render::grid;

    #[test]
    fn arrows_stay_inside_the_grid() {
        // 3×3, сім плиток: 0 1 2 / 3 4 5 / 6 . .
        let n = 7;
        assert_eq!(step(0, n, 3, Dir::Left), 0);
        assert_eq!(step(0, n, 3, Dir::Up), 0);
        assert_eq!(step(0, n, 3, Dir::Right), 1);
        assert_eq!(step(2, n, 3, Dir::Right), 2);
        assert_eq!(step(2, n, 3, Dir::Down), 5);
        // Під плиткою 5 порожньо: вибір лишається.
        assert_eq!(step(5, n, 3, Dir::Down), 5);
        assert_eq!(step(3, n, 3, Dir::Down), 6);
        assert_eq!(step(6, n, 3, Dir::Right), 6);
        assert_eq!(step(6, n, 3, Dir::Up), 3);
        assert_eq!(step(4, n, 3, Dir::Left), 3);
        // Одна плитка.
        for d in [Dir::Left, Dir::Right, Dir::Up, Dir::Down] {
            assert_eq!(step(0, 1, 1, d), 0);
        }
    }

    #[test]
    fn hit_finds_tile_and_skips_gaps() {
        let cells = grid(2, 2, 100, 50, 2);
        assert_eq!(hit(&cells, 4, 10.0, 10.0), Some(0));
        assert_eq!(hit(&cells, 4, 60.0, 40.0), Some(3));
        // Проміжок.
        assert_eq!(hit(&cells, 4, 50.0, 10.0), None);
        // Порожня комірка (плиток лише три).
        assert_eq!(hit(&cells, 3, 60.0, 40.0), None);
    }
}
