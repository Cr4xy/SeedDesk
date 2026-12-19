// A number from 0 to 1 that one whole-numbered cell keeps, in whole-number
// arithmetic every intermediate of which stays below 2^20, so every float
// renderer computes the same lattice as the CPU evaluator.
float seeddesk_window_cell(vec2 cell) {
    float a = seeddesk_mod(cell.x, 1021.0);
    float b = seeddesk_mod(cell.y, 1019.0);
    a = seeddesk_mod(a * a + b + 17.0, 1009.0);
    b = seeddesk_mod(b * b + a + 29.0, 1013.0);
    float v = seeddesk_mod(a * b, 1021.0);
    v = seeddesk_mod(v * v + a + b, 1019.0);
    v = seeddesk_mod(v * v, 1009.0);
    return v / 1008.0;
}
