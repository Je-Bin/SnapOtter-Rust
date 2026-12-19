//! Encodeur QR, aligne sur le paquet npm `qrcode` 1.5.4 utilise par
//! l amont.
//!
//! L amont rend la matrice de modules (npm qrcode), puis l agrandit au plus
//! proche voisin. L encodeur ci-dessous produit la meme matrice, module pour
//! module : meme decoupage en segments, meme version, meme masque.

/// Nombre total de mots de code (donnees + correction) par version.
const CODEWORDS_COUNT: [usize; 41] = [
    0, 26, 44, 70, 100, 134, 172, 196, 242, 292, 346, 404, 466, 532, 581, 655, 733, 815, 901,
    991, 1085, 1156, 1258, 1364, 1474, 1588, 1706, 1828, 1921, 2051, 2185, 2323, 2465, 2611,
    2761, 2876, 3034, 3196, 3362, 3532, 3706,
];

/// Nombre de blocs de correction par version, dans l ordre L, M, Q, H.
const EC_BLOCKS_TABLE: [usize; 160] = [
    1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 2, 2, 1, 2, 2, 4, 1, 2, 4, 4, 2, 4, 4, 4, 2, 4, 6, 5, 2, 4, 6,
    6, 2, 5, 8, 8, 4, 5, 8, 8, 4, 5, 8, 11, 4, 8, 10, 11, 4, 9, 12, 16, 4, 9, 16, 16, 6, 10, 12,
    18, 6, 10, 17, 16, 6, 11, 16, 19, 6, 13, 18, 21, 7, 14, 21, 25, 8, 16, 20, 25, 8, 17, 23, 25,
    9, 17, 23, 34, 9, 18, 25, 30, 10, 20, 27, 32, 12, 21, 29, 35, 12, 23, 34, 37, 12, 25, 34, 40,
    13, 26, 35, 42, 14, 28, 38, 45, 15, 29, 40, 48, 16, 31, 43, 51, 17, 33, 45, 54, 18, 35, 48,
    57, 19, 37, 51, 60, 19, 38, 53, 63, 20, 40, 56, 66, 21, 43, 59, 70, 22, 45, 62, 74, 24, 47,
    65, 77, 25, 49, 68, 81,
];

/// Nombre de mots de code de correction par version, dans l ordre L, M, Q, H.
const EC_CODEWORDS_TABLE: [usize; 160] = [
    7, 10, 13, 17, 10, 16, 22, 28, 15, 26, 36, 44, 20, 36, 52, 64, 26, 48, 72, 88, 36, 64, 96,
    112, 40, 72, 108, 130, 48, 88, 132, 156, 60, 110, 160, 192, 72, 130, 192, 224, 80, 150, 224,
    264, 96, 176, 260, 308, 104, 198, 288, 352, 120, 216, 320, 384, 132, 240, 360, 432, 144, 280,
    408, 480, 168, 308, 448, 532, 180, 338, 504, 588, 196, 364, 546, 650, 224, 416, 600, 700,
    224, 442, 644, 750, 252, 476, 690, 816, 270, 504, 750, 900, 300, 560, 810, 960, 312, 588, 870,
    1050, 336, 644, 952, 1110, 360, 700, 1020, 1200, 390, 728, 1050, 1260, 420, 784, 1140, 1350,
    450, 812, 1200, 1440, 480, 868, 1290, 1530, 510, 924, 1350, 1620, 540, 980, 1440, 1710, 570,
    1036, 1530, 1800, 570, 1064, 1590, 1890, 600, 1120, 1680, 1980, 630, 1204, 1770, 2100, 660,
    1260, 1860, 2220, 720, 1316, 1950, 2310, 750, 1372, 2040, 2430,
];

/// Les quatre niveaux de correction d erreur.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Level {
    L,
    M,
    Q,
    H,
}

impl Level {
    /// Les bits de niveau dans l information de format (npm qrcode).
    fn format_bits(self) -> u32 {
        match self {
            Level::L => 1,
            Level::M => 0,
            Level::Q => 3,
            Level::H => 2,
        }
    }

    /// L indice du niveau dans les tables de correction.
    fn index(self) -> usize {
        match self {
            Level::L => 0,
            Level::M => 1,
            Level::Q => 2,
            Level::H => 3,
        }
    }

    /// Le niveau correspondant a un nom ("L", "M", "Q", "H").
    pub fn from_name(name: &str) -> Option<Level> {
        match name.trim().to_ascii_uppercase().as_str() {
            "L" => Some(Level::L),
            "M" => Some(Level::M),
            "Q" => Some(Level::Q),
            "H" => Some(Level::H),
            _ => None,
        }
    }
}

/// Les modes d encodage des segments.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Mode {
    Numeric,
    Alphanumeric,
    Byte,
}

impl Mode {
    /// L indicateur de mode (4 bits).
    fn indicator(self) -> u32 {
        match self {
            Mode::Numeric => 0b0001,
            Mode::Alphanumeric => 0b0010,
            Mode::Byte => 0b0100,
        }
    }

    /// Le nombre de bits de l indicateur de longueur, selon la version.
    fn char_count_bits(self, version: usize) -> usize {
        let table = match self {
            Mode::Numeric => [10, 12, 14],
            Mode::Alphanumeric => [9, 11, 13],
            Mode::Byte => [8, 16, 16],
        };
        if version < 10 {
            table[0]
        } else if version < 27 {
            table[1]
        } else {
            table[2]
        }
    }

    /// Le nombre de bits de donnees pour une longueur donnee.
    fn data_bits(self, length: usize) -> usize {
        match self {
            Mode::Numeric => {
                (length / 3) * 10
                    + match length % 3 {
                        0 => 0,
                        1 => 4,
                        _ => 7,
                    }
            }
            Mode::Alphanumeric => (length / 2) * 11 + (length % 2) * 6,
            Mode::Byte => length * 8,
        }
    }
}

/// Un segment de donnees.
#[derive(Clone, Debug)]
struct Segment {
    mode: Mode,
    data: String,
    /// La longueur au sens du mode : nombre de caracteres pour le numerique
    /// et l alphanumerique, nombre d octets pour le mode octet.
    length: usize,
}

/// Le caractere appartient-il a l ensemble des suites alphanumeriques de
/// l amont ? Cet ensemble ne contient pas les chiffres, contrairement a
/// l ensemble de test de l encodeur : une suite de chiffres est donc une
/// suite numerique, jamais alphanumerique.
fn is_alphanumeric_char(c: char) -> bool {
    c.is_ascii_uppercase() || " $%*+-./:".contains(c)
}

/// Le caractere appartient-il a une suite d octets ? Les suites d octets
/// excluent les lettres, les chiffres et les signes alphanumeriques.
fn is_byte_char(c: char) -> bool {
    !c.is_ascii_digit() && !is_alphanumeric_char(c)
}

/// Le decoupage brut de la chaine : les runs numeriques, alphanumeriques et
/// octet, concatenes dans l ordre du paquet npm (numerique, alphanumerique,
/// octet) puis tries par position.
fn raw_split(text: &str) -> Vec<(Mode, String, usize)> {
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    // Chaque expression reguliere de l amont est appliquee a toute la
    // chaine : les segments candidats se chevauchent (une suite de chiffres
    // est aussi alphanumerique), et l optimiseur choisit ensuite la chaine
    // la moins couteuse.
    let mut numeric: Vec<(Mode, String, usize)> = Vec::new();
    let mut alphanumeric: Vec<(Mode, String, usize)> = Vec::new();
    let mut byte: Vec<(Mode, String, usize)> = Vec::new();
    let mut index = 0;
    while index < chars.len() {
        if !chars[index].1.is_ascii_digit() {
            index += 1;
            continue;
        }
        let start = chars[index].0;
        let mut end = index + 1;
        while end < chars.len() && chars[end].1.is_ascii_digit() {
            end += 1;
        }
        if end > index {
            let stop = chars[end - 1].0 + chars[end - 1].1.len_utf8();
            numeric.push((Mode::Numeric, text[start..stop].to_string(), start));
        }
        index = end;
    }
    let mut index = 0;
    while index < chars.len() {
        if !is_alphanumeric_char(chars[index].1) {
            index += 1;
            continue;
        }
        let start = chars[index].0;
        let mut end = index + 1;
        while end < chars.len() && is_alphanumeric_char(chars[end].1) {
            end += 1;
        }
        if end > index {
            let stop = chars[end - 1].0 + chars[end - 1].1.len_utf8();
            alphanumeric.push((Mode::Alphanumeric, text[start..stop].to_string(), start));
        }
        index = end;
    }
    let mut index = 0;
    while index < chars.len() {
        if !is_byte_char(chars[index].1) {
            index += 1;
            continue;
        }
        let start = chars[index].0;
        let mut end = index + 1;
        while end < chars.len() && is_byte_char(chars[end].1) {
            end += 1;
        }
        if end > index {
            let stop = chars[end - 1].0 + chars[end - 1].1.len_utf8();
            byte.push((Mode::Byte, text[start..stop].to_string(), start));
        }
        index = end;
    }
    let mut all = Vec::new();
    all.extend(numeric);
    all.extend(alphanumeric);
    all.extend(byte);
    // Tri stable par position, comme le tri de JavaScript.
    all.sort_by_key(|(_, _, position)| *position);
    all
}

/// Un noeud du graphe de segments : un texte avec un mode possible.
#[derive(Clone, Debug)]
struct Node {
    mode: Mode,
    data: String,
    length: usize,
}

/// Les noeuds possibles pour un segment brut.
fn build_nodes(raw: &[(Mode, String, usize)]) -> Vec<Vec<Node>> {
    let mut nodes = Vec::new();
    for (mode, data, _) in raw {
        let byte_length = data.len();
        let length = match mode {
            Mode::Numeric | Mode::Alphanumeric => data.chars().count(),
            Mode::Byte => byte_length,
        };
        let group = match mode {
            Mode::Numeric => vec![
                Node { mode: Mode::Numeric, data: data.clone(), length },
                Node { mode: Mode::Alphanumeric, data: data.clone(), length },
                Node { mode: Mode::Byte, data: data.clone(), length: byte_length },
            ],
            Mode::Alphanumeric => vec![
                Node { mode: Mode::Alphanumeric, data: data.clone(), length },
                Node { mode: Mode::Byte, data: data.clone(), length: byte_length },
            ],
            Mode::Byte => vec![Node { mode: Mode::Byte, data: data.clone(), length: byte_length }],
        };
        nodes.push(group);
    }
    nodes
}

/// Le decoupage optimise : le chemin le plus court dans le graphe des
/// segments, comme le dijkstra du paquet npm.
fn optimize_segments(text: &str, version: usize) -> Vec<Segment> {
    let raw = raw_split(text);
    let groups = build_nodes(&raw);
    if groups.is_empty() {
        return Vec::new();
    }
    // Le graphe est une chaine de groupes : le chemin le plus court se calcule
    // de groupe en groupe.
    let mut previous: Vec<Node> = vec![Node {
        mode: Mode::Byte,
        data: String::new(),
        length: 0,
    }];
    let mut previous_costs: Vec<usize> = vec![0];
    let mut previous_paths: Vec<Vec<Node>> = vec![Vec::new()];
    let mut mixed = true;
    for group in &groups {
        let mut costs = Vec::with_capacity(group.len());
        let mut paths = Vec::with_capacity(group.len());
        for node in group {
            let mut best_cost = usize::MAX;
            let mut best_path: Vec<Node> = Vec::new();
            for (index, previous_node) in previous.iter().enumerate() {
                let cost = if !mixed && previous_node.mode == node.mode {
                    // Le groupe se poursuit : cout marginal du morceau.
                    let marginal = node.mode.data_bits(previous_node.length + node.length)
                        - node.mode.data_bits(previous_node.length);
                    previous_costs[index] + marginal
                } else {
                    // Changement de mode : le morceau est compte en entier,
                    // avec l indicateur de mode et de longueur.
                    node.mode.data_bits(node.length)
                        + 4
                        + node.mode.char_count_bits(version)
                        + previous_costs[index]
                };
                if cost < best_cost {
                    best_cost = cost;
                    best_path = previous_paths[index].clone();
                }
            }
            let mut path = best_path;
            path.push(node.clone());
            costs.push(best_cost);
            paths.push(path);
        }
        previous = group.clone();
        previous_costs = costs;
        previous_paths = paths;
        mixed = false;
    }
    // Le chemin retenu est celui du dernier groupe le moins cher.
    let mut best = 0;
    for (index, cost) in previous_costs.iter().enumerate() {
        if *cost < previous_costs[best] {
            best = index;
        }
    }
    let chosen = previous_paths.into_iter().nth(best).unwrap_or_default();
    // Les morceaux de meme mode consecutive sont fusionnes.
    let mut segments: Vec<Segment> = Vec::new();
    for node in chosen {
        match segments.last_mut() {
            Some(last) if last.mode == node.mode => {
                last.data.push_str(&node.data);
                last.length = match node.mode {
                    Mode::Byte => last.data.len(),
                    _ => last.data.chars().count(),
                };
            }
            _ => {
                let length = match node.mode {
                    Mode::Byte => node.data.len(),
                    _ => node.data.chars().count(),
                };
                segments.push(Segment { mode: node.mode, data: node.data, length });
            }
        }
    }
    segments
}

/// Le nombre de mots de code de donnees disponibles pour une version et un
/// niveau.
fn data_codewords(version: usize, level: Level) -> usize {
    CODEWORDS_COUNT[version] - EC_CODEWORDS_TABLE[(version - 1) * 4 + level.index()]
}

/// La capacite d une version pour un mode donne, en caracteres.
fn capacity(version: usize, level: Level, mode: Mode) -> usize {
    let usable = data_codewords(version, level) * 8 - mode.char_count_bits(version) - 4;
    // La division est faite en virgule flottante, comme en JavaScript :
    // arrondir avant de multiplier changerait la version retenue.
    match mode {
        Mode::Numeric => ((usable as f64 / 10.0) * 3.0).floor() as usize,
        Mode::Alphanumeric => ((usable as f64 / 11.0) * 2.0).floor() as usize,
        Mode::Byte => usable / 8,
    }
}

/// Le nombre de bits occupes par des segments pour une version.
fn total_bits(segments: &[Segment], version: usize) -> usize {
    segments
        .iter()
        .map(|segment| segment.mode.char_count_bits(version) + 4 + segment.mode.data_bits(segment.length))
        .sum()
}

/// La plus petite version qui contient les segments.
fn best_version(segments: &[Segment], level: Level) -> Option<usize> {
    if segments.is_empty() {
        return Some(1);
    }
    if segments.len() == 1 {
        let segment = &segments[0];
        for version in 1..=40 {
            if segment.length <= capacity(version, level, segment.mode) {
                return Some(version);
            }
        }
        return None;
    }
    for version in 1..=40 {
        let bits = total_bits(segments, version);
        if bits <= data_codewords(version, level) * 8 {
            return Some(version);
        }
    }
    None
}

/// Un tampon de bits.
#[derive(Default)]
struct BitBuffer {
    bits: Vec<bool>,
}

impl BitBuffer {
    fn put(&mut self, value: u32, length: usize) {
        for index in (0..length).rev() {
            self.bits.push((value >> index) & 1 == 1);
        }
    }

    fn len(&self) -> usize {
        self.bits.len()
    }
}

/// Les mots de code, donnes puis correction, entrelaces.
fn create_codewords(buffer: &BitBuffer, version: usize, level: Level) -> Vec<u8> {
    let total_codewords = CODEWORDS_COUNT[version];
    let ec_total_codewords = EC_CODEWORDS_TABLE[(version - 1) * 4 + level.index()];
    let data_total_codewords = total_codewords - ec_total_codewords;
    let ec_total_blocks = EC_BLOCKS_TABLE[(version - 1) * 4 + level.index()];
    let blocks_in_group2 = total_codewords % ec_total_blocks;
    let blocks_in_group1 = ec_total_blocks - blocks_in_group2;
    let total_codewords_in_group1 = total_codewords / ec_total_blocks;
    let data_codewords_in_group1 = data_total_codewords / ec_total_blocks;
    let data_codewords_in_group2 = data_codewords_in_group1 + 1;
    let ec_count = total_codewords_in_group1 - data_codewords_in_group1;

    let mut bytes: Vec<u8> = Vec::with_capacity(buffer.len() / 8);
    for chunk in buffer.bits.chunks(8) {
        let mut byte = 0u8;
        for bit in chunk {
            byte = (byte << 1) | u8::from(*bit);
        }
        bytes.push(byte);
    }

    let mut data_blocks: Vec<Vec<u8>> = Vec::with_capacity(ec_total_blocks);
    let mut offset = 0;
    for block in 0..ec_total_blocks {
        let size = if block < blocks_in_group1 {
            data_codewords_in_group1
        } else {
            data_codewords_in_group2
        };
        data_blocks.push(bytes[offset..offset + size].to_vec());
        offset += size;
    }
    let ec_blocks: Vec<Vec<u8>> = data_blocks
        .iter()
        .map(|block| reed_solomon(block, ec_count))
        .collect();

    let mut data = Vec::with_capacity(total_codewords);
    let max_data = data_blocks.iter().map(|block| block.len()).max().unwrap_or(0);
    for index in 0..max_data {
        for block in &data_blocks {
            if index < block.len() {
                data.push(block[index]);
            }
        }
    }
    for index in 0..ec_count {
        for block in &ec_blocks {
            data.push(block[index]);
        }
    }
    data
}

/// La multiplication dans GF(256), polynome generateur 0x11D.
fn gf_mul(a: u8, b: u8) -> u8 {
    let mut result = 0u16;
    let mut a = a as u16;
    let mut b = b as u16;
    while b != 0 {
        if b & 1 != 0 {
            result ^= a;
        }
        b >>= 1;
        a <<= 1;
        if a & 0x100 != 0 {
            a ^= 0x11D;
        }
    }
    result as u8
}

/// L exponentielle de alpha dans GF(256).
fn gf_exp(mut exponent: u32) -> u8 {
    let mut result = 1u8;
    let mut base = 2u8;
    while exponent > 0 {
        if exponent & 1 == 1 {
            result = gf_mul(result, base);
        }
        base = gf_mul(base, base);
        exponent >>= 1;
    }
    result
}

/// Le polynome generateur de Reed-Solomon, coefficients decroissants.
fn rs_generator(degree: usize) -> Vec<u8> {
    let mut generator = vec![1u8];
    for index in 0..degree {
        let alpha = gf_exp(index as u32);
        let mut next = vec![0u8; generator.len() + 1];
        for (position, &coefficient) in generator.iter().enumerate() {
            next[position] ^= coefficient;
            next[position + 1] ^= gf_mul(alpha, coefficient);
        }
        generator = next;
    }
    generator
}

/// Les mots de code de correction d un bloc.
fn reed_solomon(data: &[u8], ec_count: usize) -> Vec<u8> {
    let generator = rs_generator(ec_count);
    let mut buffer = data.to_vec();
    buffer.extend(std::iter::repeat(0u8).take(ec_count));
    for index in 0..data.len() {
        let coefficient = buffer[index];
        if coefficient != 0 {
            for offset in 1..=ec_count {
                buffer[index + offset] ^= gf_mul(generator[offset], coefficient);
            }
        }
    }
    buffer[data.len()..].to_vec()
}

/// La matrice de modules.
struct Matrix {
    size: usize,
    data: Vec<bool>,
    reserved: Vec<bool>,
}

impl Matrix {
    fn new(size: usize) -> Matrix {
        Matrix {
            size,
            data: vec![false; size * size],
            reserved: vec![false; size * size],
        }
    }

    fn get(&self, row: usize, col: usize) -> bool {
        self.data[row * self.size + col]
    }

    fn set(&mut self, row: usize, col: usize, value: bool, reserve: bool) {
        let index = row * self.size + col;
        self.data[index] = value;
        if reserve {
            self.reserved[index] = true;
        }
    }

    fn is_reserved(&self, row: usize, col: usize) -> bool {
        self.reserved[row * self.size + col]
    }

    fn xor(&mut self, row: usize, col: usize, value: bool) {
        let index = row * self.size + col;
        self.data[index] ^= value;
    }
}

/// Les positions des reperes d alignement.
fn alignment_positions(version: usize) -> Vec<(usize, usize)> {
    if version == 1 {
        return Vec::new();
    }
    let size = version * 4 + 17;
    let count = version / 7 + 2;
    let intervals = if size == 145 {
        26
    } else {
        ((size as f64 - 13.0) / (2 * count - 2) as f64).ceil() as usize * 2
    };
    let mut positions = vec![size - 7];
    for index in 1..count - 1 {
        positions.push(positions[index - 1] - intervals);
    }
    positions.push(6);
    positions.reverse();
    let mut coords = Vec::new();
    let length = positions.len();
    for row in 0..length {
        for col in 0..length {
            if (row == 0 && col == 0)
                || (row == 0 && col == length - 1)
                || (row == length - 1 && col == 0)
            {
                continue;
            }
            coords.push((positions[row], positions[col]));
        }
    }
    coords
}

/// Le nombre de bits d une valeur.
fn bch_digit(mut data: u32) -> u32 {
    let mut digit = 0;
    while data != 0 {
        digit += 1;
        data >>= 1;
    }
    digit
}

/// L information de format (15 bits).
fn format_bits(level: Level, mask: usize) -> u32 {
    const G15: u32 = (1 << 10) | (1 << 8) | (1 << 5) | (1 << 4) | (1 << 2) | (1 << 1) | 1;
    const G15_MASK: u32 = (1 << 14) | (1 << 12) | (1 << 10) | (1 << 4) | (1 << 1);
    let g15_bch = bch_digit(G15);
    let data = (level.format_bits() << 3) | mask as u32;
    let mut d = data << 10;
    while bch_digit(d) >= g15_bch {
        d ^= G15 << (bch_digit(d) - g15_bch);
    }
    ((data << 10) | d) ^ G15_MASK
}

/// L information de version (18 bits).
fn version_bits(version: usize) -> u32 {
    const G18: u32 = (1 << 12) | (1 << 11) | (1 << 10) | (1 << 9) | (1 << 8) | (1 << 5) | (1 << 2) | 1;
    let g18_bch = bch_digit(G18);
    let mut d = (version as u32) << 12;
    while bch_digit(d) >= g18_bch {
        d ^= G18 << (bch_digit(d) - g18_bch);
    }
    ((version as u32) << 12) | d
}

/// Le masque a la position (i, j).
fn mask_at(pattern: usize, i: usize, j: usize) -> bool {
    match pattern {
        0 => (i + j) % 2 == 0,
        1 => i % 2 == 0,
        2 => j % 3 == 0,
        3 => (i + j) % 3 == 0,
        4 => (i / 2 + j / 3) % 2 == 0,
        5 => (i * j) % 2 + (i * j) % 3 == 0,
        6 => ((i * j) % 2 + (i * j) % 3) % 2 == 0,
        7 => ((i * j) % 3 + (i + j) % 2) % 2 == 0,
        _ => false,
    }
}

/// Applique (ou retire) un masque.
fn apply_mask(pattern: usize, matrix: &mut Matrix) {
    for col in 0..matrix.size {
        for row in 0..matrix.size {
            if matrix.is_reserved(row, col) {
                continue;
            }
            matrix.xor(row, col, mask_at(pattern, row, col));
        }
    }
}

/// La penalite N1 : series de cinq modules identiques.
fn penalty_n1(matrix: &Matrix) -> usize {
    let size = matrix.size;
    let mut points = 0;
    for row in 0..size {
        let mut same_col = 0;
        let mut same_row = 0;
        let mut last_col: Option<bool> = None;
        let mut last_row: Option<bool> = None;
        for col in 0..size {
            let module = matrix.get(row, col);
            if Some(module) == last_col {
                same_col += 1;
            } else {
                if same_col >= 5 {
                    points += 3 + (same_col - 5);
                }
                last_col = Some(module);
                same_col = 1;
            }
            let module = matrix.get(col, row);
            if Some(module) == last_row {
                same_row += 1;
            } else {
                if same_row >= 5 {
                    points += 3 + (same_row - 5);
                }
                last_row = Some(module);
                same_row = 1;
            }
        }
        if same_col >= 5 {
            points += 3 + (same_col - 5);
        }
        if same_row >= 5 {
            points += 3 + (same_row - 5);
        }
    }
    points
}

/// La penalite N2 : blocs de 2x2 de meme couleur.
fn penalty_n2(matrix: &Matrix) -> usize {
    let size = matrix.size;
    let mut points = 0;
    for row in 0..size - 1 {
        for col in 0..size - 1 {
            let total = matrix.get(row, col) as usize
                + matrix.get(row, col + 1) as usize
                + matrix.get(row + 1, col) as usize
                + matrix.get(row + 1, col + 1) as usize;
            if total == 4 || total == 0 {
                points += 1;
            }
        }
    }
    points * 3
}

/// La penalite N3 : motif 1:1:3:1:1.
fn penalty_n3(matrix: &Matrix) -> usize {
    let size = matrix.size;
    let mut points = 0;
    for row in 0..size {
        let mut bits_col = 0u32;
        let mut bits_row = 0u32;
        for col in 0..size {
            bits_col = ((bits_col << 1) & 0x7FF) | u32::from(matrix.get(row, col));
            if col >= 10 && (bits_col == 0x5D0 || bits_col == 0x05D) {
                points += 1;
            }
            bits_row = ((bits_row << 1) & 0x7FF) | u32::from(matrix.get(col, row));
            if col >= 10 && (bits_row == 0x5D0 || bits_row == 0x05D) {
                points += 1;
            }
        }
    }
    points * 40
}

/// La penalite N4 : proportion de modules sombres.
fn penalty_n4(matrix: &Matrix) -> usize {
    let total = matrix.data.len();
    let dark = matrix.data.iter().filter(|value| **value).count();
    let ratio = (dark as f64 * 100.0 / total as f64 / 5.0).ceil() as i64 - 10;
    (ratio.abs() as usize) * 10
}

/// Le masque de moindre penalite.
fn best_mask(matrix: &mut Matrix, level: Level) -> usize {
    let mut best = 0;
    let mut lower = usize::MAX;
    for pattern in 0..8 {
        setup_format_info(matrix, level, pattern);
        apply_mask(pattern, matrix);
        let penalty = penalty_n1(matrix) + penalty_n2(matrix) + penalty_n3(matrix) + penalty_n4(matrix);
        apply_mask(pattern, matrix);
        if penalty < lower {
            lower = penalty;
            best = pattern;
        }
    }
    best
}

/// Les reperes de synchronisation.
fn setup_timing_pattern(matrix: &mut Matrix) {
    let size = matrix.size;
    for row in 8..size - 8 {
        let value = row % 2 == 0;
        matrix.set(row, 6, value, true);
        matrix.set(6, row, value, true);
    }
}

/// Les reperes de position (finder).
fn setup_finder_pattern(matrix: &mut Matrix) {
    let size = matrix.size;
    let positions = [(0, 0), (0, size - 7), (size - 7, 0)];
    for (row, col) in positions {
        for r in -1i32..=7 {
            if row as i32 + r < 0 || size as i32 <= row as i32 + r {
                continue;
            }
            for c in -1i32..=7 {
                if col as i32 + c < 0 || size as i32 <= col as i32 + c {
                    continue;
                }
                let value = (r >= 0 && r <= 6 && (c == 0 || c == 6))
                    || (c >= 0 && c <= 6 && (r == 0 || r == 6))
                    || (r >= 2 && r <= 4 && c >= 2 && c <= 4);
                matrix.set((row as i32 + r) as usize, (col as i32 + c) as usize, value, true);
            }
        }
    }
}

/// Les reperes d alignement.
fn setup_alignment_pattern(matrix: &mut Matrix, version: usize) {
    for (row, col) in alignment_positions(version) {
        for r in -2i32..=2 {
            for c in -2i32..=2 {
                let value = r == -2 || r == 2 || c == -2 || c == 2 || (r == 0 && c == 0);
                matrix.set((row as i32 + r) as usize, (col as i32 + c) as usize, value, true);
            }
        }
    }
}

/// L information de version.
fn setup_version_info(matrix: &mut Matrix, version: usize) {
    let size = matrix.size;
    let bits = version_bits(version);
    for index in 0..18 {
        let row = index / 3;
        let col = index % 3 + size - 8 - 3;
        let value = (bits >> index) & 1 == 1;
        matrix.set(row, col, value, true);
        matrix.set(col, row, value, true);
    }
}

/// L information de format.
fn setup_format_info(matrix: &mut Matrix, level: Level, mask: usize) {
    let size = matrix.size;
    let bits = format_bits(level, mask);
    for index in 0..15 {
        let value = (bits >> index) & 1 == 1;
        if index < 6 {
            matrix.set(index, 8, value, true);
        } else if index < 8 {
            matrix.set(index + 1, 8, value, true);
        } else {
            matrix.set(size - 15 + index, 8, value, true);
        }
        if index < 8 {
            matrix.set(8, size - index - 1, value, true);
        } else if index < 9 {
            matrix.set(8, 15 - index - 1 + 1, value, true);
        } else {
            matrix.set(8, 15 - index - 1, value, true);
        }
    }
    matrix.set(size - 8, 8, true, true);
}

/// Les donnees, posees en zigzag.
fn setup_data(matrix: &mut Matrix, data: &[u8]) {
    let size = matrix.size;
    let mut inc: i32 = -1;
    let mut row = size as i32 - 1;
    let mut bit_index: i32 = 7;
    let mut byte_index = 0usize;
    let mut col = size as i32 - 1;
    while col > 0 {
        if col == 6 {
            col -= 1;
        }
        loop {
            for c in 0..2 {
                let column = (col - c) as usize;
                if !matrix.is_reserved(row as usize, column) {
                    let mut dark = false;
                    if byte_index < data.len() {
                        dark = (data[byte_index] >> bit_index) & 1 == 1;
                    }
                    matrix.set(row as usize, column, dark, false);
                    bit_index -= 1;
                    if bit_index == -1 {
                        byte_index += 1;
                        bit_index = 7;
                    }
                }
            }
            row += inc;
            if row < 0 || size as i32 <= row {
                row -= inc;
                inc = -inc;
                break;
            }
        }
        col -= 2;
    }
}

/// La matrice de modules d un code QR.
/// Chaque ligne est un rang de modules : vrai pour un module sombre.
pub fn encode(text: &str, level: Level) -> Result<Vec<Vec<bool>>, String> {
    if text.is_empty() {
        return Err("No input text".to_string());
    }
    let raw = raw_split(text);
    let raw_segments: Vec<Segment> = raw
        .iter()
        .map(|(mode, data, _)| {
            let length = match mode {
                Mode::Byte => data.len(),
                _ => data.chars().count(),
            };
            Segment { mode: *mode, data: data.clone(), length }
        })
        .collect();
    let estimated = best_version(&raw_segments, level).unwrap_or(40);
    let segments = optimize_segments(text, estimated);
    let version = best_version(&segments, level)
        .ok_or_else(|| "The amount of data is too big to be stored in a QR Code".to_string())?;

    let mut buffer = BitBuffer::default();
    for segment in &segments {
        buffer.put(segment.mode.indicator(), 4);
        buffer.put(segment.length as u32, segment.mode.char_count_bits(version));
        match segment.mode {
            Mode::Numeric => {
                let digits: Vec<char> = segment.data.chars().collect();
                let mut index = 0;
                while index < digits.len() {
                    let take = (digits.len() - index).min(3);
                    let mut value = 0u32;
                    for offset in 0..take {
                        value = value * 10 + digits[index + offset].to_digit(10).unwrap_or(0);
                    }
                    let length = match take {
                        3 => 10,
                        2 => 7,
                        _ => 4,
                    };
                    buffer.put(value, length);
                    index += 3;
                }
            }
            Mode::Alphanumeric => {
                let chars: Vec<char> = segment.data.chars().collect();
                let mut index = 0;
                while index < chars.len() {
                    let first = alphanumeric_value(chars[index]);
                    if index + 1 < chars.len() {
                        let second = alphanumeric_value(chars[index + 1]);
                        buffer.put(first * 45 + second, 11);
                        index += 2;
                    } else {
                        buffer.put(first, 6);
                        index += 1;
                    }
                }
            }
            Mode::Byte => {
                for byte in segment.data.as_bytes() {
                    buffer.put(*byte as u32, 8);
                }
            }
        }
    }
    let data_bits = data_codewords(version, level) * 8;
    if buffer.len() + 4 <= data_bits {
        buffer.put(0, 4);
    }
    while buffer.len() % 8 != 0 {
        buffer.put(0, 1);
    }
    let remaining = (data_bits - buffer.len()) / 8;
    for index in 0..remaining {
        buffer.put(if index % 2 == 1 { 0x11 } else { 0xEC }, 8);
    }
    let codewords = create_codewords(&buffer, version, level);

    let size = version * 4 + 17;
    let mut matrix = Matrix::new(size);
    setup_finder_pattern(&mut matrix);
    setup_timing_pattern(&mut matrix);
    setup_alignment_pattern(&mut matrix, version);
    setup_format_info(&mut matrix, level, 0);
    if version >= 7 {
        setup_version_info(&mut matrix, version);
    }
    setup_data(&mut matrix, &codewords);
    let mask = best_mask(&mut matrix, level);
    apply_mask(mask, &mut matrix);
    setup_format_info(&mut matrix, level, mask);

    let mut rows = Vec::with_capacity(size);
    for row in 0..size {
        let mut line = Vec::with_capacity(size);
        for col in 0..size {
            line.push(matrix.get(row, col));
        }
        rows.push(line);
    }
    Ok(rows)
}

/// La valeur d un caractere alphanumerique du QR.
fn alphanumeric_value(c: char) -> u32 {
    match c {
        '0'..='9' => c as u32 - '0' as u32,
        'A'..='Z' => c as u32 - 'A' as u32 + 10,
        ' ' => 36,
        '$' => 37,
        '%' => 38,
        '*' => 39,
        '+' => 40,
        '-' => 41,
        '.' => 42,
        '/' => 43,
        ':' => 44,
        _ => 36,
    }
}

#[cfg(test)]
mod tests {


    use super::{encode, Level};

    /// Compare l encodeur a la reference du paquet npm qrcode 1.5.4.
    ///
    /// La reference est produite par un script de validation (48 matrices
    /// tirees du paquet npm) ; absente des depots, elle n est pas dans le
    /// chemin par defaut : le test est donc ignore, sauf si la variable
    /// SNAP_QR_REFERENCE pointe vers elle.
    #[test]
    fn la_matrice_correspond_a_la_reference_npm() {
        let path = std::env::var("SNAP_QR_REFERENCE").unwrap_or_default();
        if path.is_empty() {
            return;
        }
        let raw = match std::fs::read_to_string(&path) {
            Ok(raw) => raw,
            Err(_) => return,
        };
        let cases: serde_json::Value = serde_json::from_str(&raw).expect("reference illisible");
        let mut verifies = 0;
        let mut ecarts = Vec::new();
        for case in cases.as_array().expect("liste de cas") {
            let text = case["text"].as_str().unwrap_or_default();
            let level = match case["level"].as_str().unwrap_or("M") {
                "L" => Level::L,
                "Q" => Level::Q,
                "H" => Level::H,
                _ => Level::M,
            };
            let expected: Vec<bool> = case["data"]
                .as_array()
                .expect("modules")
                .iter()
                .map(|value| value.as_u64().unwrap_or(0) == 1)
                .collect();
            let size = case["size"].as_u64().unwrap_or(0) as usize;
            let matrix = match encode(text, level) {
                Ok(matrix) => matrix,
                Err(_) => {
                    ecarts.push(format!("{text:?} : erreur"));
                    continue;
                }
            };
            if matrix.len() != size {
                ecarts.push(format!("{text:?} : taille {} au lieu de {size}", matrix.len()));
                continue;
            }
            let mut different = 0;
            for row in 0..size {
                for col in 0..size {
                    if matrix[row][col] != expected[row * size + col] {
                        different += 1;
                    }
                }
            }
            if different != 0 {
                ecarts.push(format!("{text:?} : {different} modules differents"));
            }
            verifies += 1;
        }
        assert!(verifies > 0, "aucun cas verifie");
        assert!(ecarts.is_empty(), "ecarts : {}", ecarts.join(" ; "));
    }
}
