# 命令菜单重复显示 - 调试分析

## 问题
截图显示命令自动完成菜单重复显示 4-5 次。

## 代码分析

### 渲染流程
1. `ui::render()` (line 54) → 主入口
2. `suggestion_menu_lines()` (line 2035) → 生成菜单行
3. `lines.extend(menu)` (line 587-594) → 添加到输出

### 关键函数

**suggestion_menu_lines()** (line 2035-2106)
```rust
let visible = suggestion_footer_visible(state);  // 返回 1-6
state.suggestions.iter()
    .skip(start)
    .take(visible)  // 应该只取 visible 行
    .collect()
```

**suggestion_footer_visible()** (line 1915-1917)
```rust
usize::from(state.size.1.saturating_sub(3)).clamp(1, 6)
// 终端高度 - 3，限制在 1-6 行
```

### 可能原因

#### 1. ✅ 逻辑正确但有 Bug
- `take(visible)` 应该限制行数
- 但截图显示超过 6 行的重复

#### 2. 🔴 Ink diff 渲染问题
- `ink::write_diff()` 可能输出重复
- Diff 算法计算错误

#### 3. 🔴 Resize 触发多次渲染
- 快速 resize → 多次渲染叠加
- `reset_viewport()` 清屏不彻底

#### 4. 🔴 State 污染
- `state.suggestions` 包含重复项
- 状态更新时未正确清理

## 调试步骤

### 步骤 1: 添加断言
在 `suggestion_menu_lines()` 返回前：
```rust
let result = state.suggestions...collect();
assert!(result.len() <= visible);
result
```

### 步骤 2: 日志追踪
```rust
eprintln!("DEBUG: menu lines = {}, visible = {}", result.len(), visible);
```

### 步骤 3: 检查 state.suggestions
```rust
eprintln!("DEBUG: total suggestions = {}", state.suggestions.len());
```

### 步骤 4: 检查渲染次数
在 `ui::render()` 入口：
```rust
static COUNTER: AtomicUsize = AtomicUsize::new(0);
eprintln!("DEBUG: render #{}", COUNTER.fetch_add(1, Ordering::Relaxed));
```

## 推荐修复方案

### 方案 A: 强制截断（防守性）
```rust
fn suggestion_menu_lines(...) -> Vec<Line<'static>> {
    let mut lines = ...collect();
    lines.truncate(visible);  // 强制截断
    lines
}
```

### 方案 B: 增强 reset_viewport
在 resize 时不仅清屏，还清空状态：
```rust
renderer.reset_viewport()?;
renderer.previous = None;  // 确保下次完全重绘
```

### 方案 C: 检查 state 更新
确保每次渲染前 `state.suggestions` 是干净的。

## 下一步
需要用户提供：
1. 重复何时出现（启动时？resize 时？）
2. 重复次数是否固定
3. 是否可以稳定复现
