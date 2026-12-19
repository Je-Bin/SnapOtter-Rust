//! Modeles de collage, transcrits de l'amont (apps/api/src/routes/tools/collage.ts).
//!
//! Chaque modele decrit une grille (poids des colonnes et des lignes, en
//! fractions) et les cellules occupees (plages 1-based inclusives).

/// Modele de collage.
pub struct Template {
    pub id: &'static str,
    pub count: usize,
    pub columns: &'static [f64],
    pub rows: &'static [f64],
    /// (debut colonne, fin colonne, debut ligne, fin ligne), 1-based inclusives.
    pub cells: &'static [(usize, usize, usize, usize)],
}

/// Les modeles de l'amont.
pub const TEMPLATES: &[Template] = &[
    Template {
        id: "2-h-equal",
        count: 2,
        columns: &[1.0, 1.0],
        rows: &[1.0],
        cells: &[(1, 1, 1, 1), (2, 2, 1, 1)],
    },
    Template {
        id: "2-v-equal",
        count: 2,
        columns: &[1.0],
        rows: &[1.0, 1.0],
        cells: &[(1, 1, 1, 1), (1, 1, 2, 2)],
    },
    Template {
        id: "2-h-left-large",
        count: 2,
        columns: &[2.0, 1.0],
        rows: &[1.0],
        cells: &[(1, 1, 1, 1), (2, 2, 1, 1)],
    },
    Template {
        id: "2-h-right-large",
        count: 2,
        columns: &[1.0, 2.0],
        rows: &[1.0],
        cells: &[(1, 1, 1, 1), (2, 2, 1, 1)],
    },
    Template {
        id: "3-left-large",
        count: 3,
        columns: &[2.0, 1.0],
        rows: &[1.0, 1.0],
        cells: &[(1, 1, 1, 3), (2, 2, 1, 1), (2, 2, 2, 2)],
    },
    Template {
        id: "3-right-large",
        count: 3,
        columns: &[1.0, 2.0],
        rows: &[1.0, 1.0],
        cells: &[(1, 1, 1, 1), (1, 1, 2, 2), (2, 2, 1, 3)],
    },
    Template {
        id: "3-top-large",
        count: 3,
        columns: &[1.0, 1.0],
        rows: &[2.0, 1.0],
        cells: &[(1, 3, 1, 1), (1, 1, 2, 2), (2, 2, 2, 2)],
    },
    Template {
        id: "3-h-equal",
        count: 3,
        columns: &[1.0, 1.0, 1.0],
        rows: &[1.0],
        cells: &[(1, 1, 1, 1), (2, 2, 1, 1), (3, 3, 1, 1)],
    },
    Template {
        id: "3-v-equal",
        count: 3,
        columns: &[1.0],
        rows: &[1.0, 1.0, 1.0],
        cells: &[(1, 1, 1, 1), (1, 1, 2, 2), (1, 1, 3, 3)],
    },
    Template {
        id: "4-grid",
        count: 4,
        columns: &[1.0, 1.0],
        rows: &[1.0, 1.0],
        cells: &[(1, 1, 1, 1), (2, 2, 1, 1), (1, 1, 2, 2), (2, 2, 2, 2)],
    },
    Template {
        id: "4-left-large",
        count: 4,
        columns: &[2.0, 1.0],
        rows: &[1.0, 1.0, 1.0],
        cells: &[(1, 1, 1, 4), (2, 2, 1, 1), (2, 2, 2, 2), (2, 2, 3, 3)],
    },
    Template {
        id: "4-top-large",
        count: 4,
        columns: &[1.0, 1.0, 1.0],
        rows: &[2.0, 1.0],
        cells: &[(1, 4, 1, 1), (1, 1, 2, 2), (2, 2, 2, 2), (3, 3, 2, 2)],
    },
    Template {
        id: "4-bottom-large",
        count: 4,
        columns: &[1.0, 1.0, 1.0],
        rows: &[1.0, 2.0],
        cells: &[(1, 1, 1, 1), (2, 2, 1, 1), (3, 3, 1, 1), (1, 4, 2, 2)],
    },
    Template {
        id: "5-top2-bottom3",
        count: 5,
        columns: &[1.0, 1.0, 1.0, 1.0, 1.0, 1.0],
        rows: &[1.0, 1.0],
        cells: &[(1, 4, 1, 1), (4, 7, 1, 1), (1, 3, 2, 2), (3, 5, 2, 2), (5, 7, 2, 2)],
    },
    Template {
        id: "5-top3-bottom2",
        count: 5,
        columns: &[1.0, 1.0, 1.0, 1.0, 1.0, 1.0],
        rows: &[1.0, 1.0],
        cells: &[(1, 3, 1, 1), (3, 5, 1, 1), (5, 7, 1, 1), (1, 4, 2, 2), (4, 7, 2, 2)],
    },
    Template {
        id: "5-left-large",
        count: 5,
        columns: &[2.0, 1.0],
        rows: &[1.0, 1.0, 1.0, 1.0],
        cells: &[(1, 1, 1, 5), (2, 2, 1, 1), (2, 2, 2, 2), (2, 2, 3, 3), (2, 2, 4, 4)],
    },
    Template {
        id: "5-center-large",
        count: 5,
        columns: &[1.0, 2.0, 1.0],
        rows: &[1.0, 1.0],
        cells: &[(1, 1, 1, 1), (2, 2, 1, 3), (3, 3, 1, 1), (1, 1, 2, 2), (3, 3, 2, 2)],
    },
    Template {
        id: "6-grid-2x3",
        count: 6,
        columns: &[1.0, 1.0],
        rows: &[1.0, 1.0, 1.0],
        cells: &[(1, 1, 1, 1), (2, 2, 1, 1), (1, 1, 2, 2), (2, 2, 2, 2), (1, 1, 3, 3), (2, 2, 3, 3)],
    },
    Template {
        id: "6-grid-3x2",
        count: 6,
        columns: &[1.0, 1.0, 1.0],
        rows: &[1.0, 1.0],
        cells: &[(1, 1, 1, 1), (2, 2, 1, 1), (3, 3, 1, 1), (1, 1, 2, 2), (2, 2, 2, 2), (3, 3, 2, 2)],
    },
    Template {
        id: "6-top-large",
        count: 6,
        columns: &[1.0, 1.0, 1.0, 1.0, 1.0],
        rows: &[2.0, 1.0],
        cells: &[(1, 6, 1, 1), (1, 1, 2, 2), (2, 2, 2, 2), (3, 3, 2, 2), (4, 4, 2, 2), (5, 5, 2, 2)],
    },
    Template {
        id: "7-mosaic",
        count: 7,
        columns: &[1.0, 1.0, 1.0],
        rows: &[1.0, 1.0, 1.0],
        cells: &[(1, 3, 1, 1), (3, 3, 1, 1), (1, 1, 2, 2), (2, 2, 2, 2), (3, 3, 2, 2), (1, 1, 3, 3), (2, 4, 3, 3)],
    },
    Template {
        id: "8-mosaic",
        count: 8,
        columns: &[1.0, 1.0, 1.0, 1.0],
        rows: &[1.0, 1.0, 1.0],
        cells: &[(1, 3, 1, 1), (3, 3, 1, 1), (4, 4, 1, 1), (1, 1, 2, 2), (2, 2, 2, 2), (3, 5, 2, 2), (1, 3, 3, 3), (3, 5, 3, 3)],
    },
    Template {
        id: "9-grid",
        count: 9,
        columns: &[1.0, 1.0, 1.0],
        rows: &[1.0, 1.0, 1.0],
        cells: &[(1, 1, 1, 1), (2, 2, 1, 1), (3, 3, 1, 1), (1, 1, 2, 2), (2, 2, 2, 2), (3, 3, 2, 2), (1, 1, 3, 3), (2, 2, 3, 3), (3, 3, 3, 3)],
    },
];

/// Cherche un modele par identifiant.
pub fn find(id: &str) -> Option<&'static Template> {
    TEMPLATES.iter().find(|template| template.id == id)
}
