// Verilog LSP 测试文件：
// 1. 关键字高亮：module, input, output, reg, wire, always, posedge, begin, end, case, endcase 等
// 2. 关键字补全：在空白处或块内输入如 "alw"、"mod"、"beg" 按 Ctrl+Space 测试补全
// 3. 代码格式化：按 Ctrl+Shift+P 执行 "editor: format" 观察缩进自动整理

module test_counter #(
    parameter WIDTH = 8
) (
    input  wire             clk,
    input  wire             rst_n,
    input  wire             en,
    input  wire [1:0]       mode,
    output reg  [WIDTH-1:0] count
);

/* 块注释中的关键字不应被误高亮：module always begin end */
wire [WIDTH-1:0] next_val;

function [WIDTH-1:0] calc_step;
input [1:0] sel;
begin
case (sel)
2'b00: calc_step = 8'd1;
2'b01: calc_step = 8'd2;
2'b10: calc_step = 8'd4;
default: calc_step = 8'd0;
endcase
end
endfunction

assign next_val = count + calc_step(mode);

always @(posedge clk or negedge rst_n) begin
if (!rst_n) begin
count <= {WIDTH{1'b0}};
end else begin
if (en) begin
count <= next_val;
end else begin
count <= count;
end
end
end

// 系统任务与字符串中的关键字不应被误高亮
initial begin
$display("module test_counter start");
end

endmodule
