# TabTile 设置示例图

设置进程可直接嵌入 52 张独立 SVG：样式卡小样机的背景、三种出现位置和两个自定义部件各有浅深版本。40 个布局动作各用一张固定双色图，深浅色共用。文件尺寸均为逻辑 px。

预览拼图（浅色、深色各一张）不随素材入库。

## 样式卡

三张样式卡的示例不再是画好的图，由设置程序按 180×100 的比例拼出小样机（`crates/settings/ui/style_preview.slint`）：

- 背景是下表的预制图：纯色桌面上两扇示意窗口，圆角 8 的裁切画在图里，不带渐变。
- 面板、选中环、文字由 Slint 绘制，颜色取真实弹窗的配色，文字用系统字体。
- 图标是用户系统自带应用的图标，设置程序启动后在运行时读取（`crates/settings/src/samples.rs`）：macOS 为访达、备忘录、Safari 浏览器，Windows 为文件资源管理器、记事本、Microsoft Edge。仓库与安装包里不含这些图标；读不到时画灰色圆角占位块。

| 用途 | 浅色文件 | 深色文件 |
|---|---|---|
| 小样机的背景（三张样式卡共用） | [Backdrop-light.svg](style/Backdrop-light.svg) | [Backdrop-dark.svg](style/Backdrop-dark.svg) |

背景配色：浅色桌面 `#C7D1DB`、窗口 `#F4F6F8`、标题栏 `#E2E7EC`、描边 `#9FADBA`、文字条 `#C3CCD5`、圆点 `#AEB9C4`；深色桌面 `#2B3138`、窗口 `#3B424B`、标题栏 `#474F59`、描边 `#1D2227`、文字条 `#5A636E`、圆点 `#6A7480`。

## 布局快捷键

每张 28×20，对应 `crates/core/src/action.rs:145` 至第 184 行的一个动作。屏框、参考分区和箭头用描边 `#8E8E93`，目标区域与窗口用填充 `#2F7CF6`(与界面强调色相同)，深浅色卡片共用同一张图，透明度层级把屏框、参考分区和窗口分开。文件名可直接按枚举映射。

横屏示意的工作区由图内 (2,2) 起算，宽 24、高 16。表中 (x, y, w, h) 是相对于工作区的比例，坐标原点在左上。图示对应首次按键、间隙为 0。按长边划分的布局在竖屏转到纵轴，六分在竖屏按 2 列 3 行排列；连按循环和用户间隙可改变实际结果。依据 `crates/core/src/layout.rs:55`、`crates/core/src/layout.rs:120`、`crates/core/src/layout.rs:173`。

| 分类 | 动作 | 文件（枚举同文件名） | 落点或图示语义 |
|---|---|---|---|
| 半屏 | 左半 | [LeftHalf.svg](layout/LeftHalf.svg) | (0, 0, 1/2, 1) |
| 半屏 | 右半 | [RightHalf.svg](layout/RightHalf.svg) | (1/2, 0, 1/2, 1) |
| 半屏 | 上半 | [TopHalf.svg](layout/TopHalf.svg) | (0, 0, 1, 1/2) |
| 半屏 | 下半 | [BottomHalf.svg](layout/BottomHalf.svg) | (0, 1/2, 1, 1/2) |
| 半屏 | 居中半屏 | [CenterHalf.svg](layout/CenterHalf.svg) | (1/4, 0, 1/2, 1) |
| 四角 | 左上 | [TopLeft.svg](layout/TopLeft.svg) | (0, 0, 1/2, 1/2) |
| 四角 | 右上 | [TopRight.svg](layout/TopRight.svg) | (1/2, 0, 1/2, 1/2) |
| 四角 | 左下 | [BottomLeft.svg](layout/BottomLeft.svg) | (0, 1/2, 1/2, 1/2) |
| 四角 | 右下 | [BottomRight.svg](layout/BottomRight.svg) | (1/2, 1/2, 1/2, 1/2) |
| 三分 | 第一个三分之一 | [FirstThird.svg](layout/FirstThird.svg) | (0, 0, 1/3, 1) |
| 三分 | 中间三分之一 | [CenterThird.svg](layout/CenterThird.svg) | (1/3, 0, 1/3, 1) |
| 三分 | 最后三分之一 | [LastThird.svg](layout/LastThird.svg) | (2/3, 0, 1/3, 1) |
| 三分 | 前三分之二 | [FirstTwoThirds.svg](layout/FirstTwoThirds.svg) | (0, 0, 2/3, 1) |
| 三分 | 中间三分之二 | [CenterTwoThirds.svg](layout/CenterTwoThirds.svg) | (1/6, 0, 2/3, 1) |
| 三分 | 后三分之二 | [LastTwoThirds.svg](layout/LastTwoThirds.svg) | (1/3, 0, 2/3, 1) |
| 四分 | 第一个四分之一 | [FirstFourth.svg](layout/FirstFourth.svg) | (0, 0, 1/4, 1) |
| 四分 | 第二个四分之一 | [SecondFourth.svg](layout/SecondFourth.svg) | (1/4, 0, 1/4, 1) |
| 四分 | 第三个四分之一 | [ThirdFourth.svg](layout/ThirdFourth.svg) | (1/2, 0, 1/4, 1) |
| 四分 | 最后一个四分之一 | [LastFourth.svg](layout/LastFourth.svg) | (3/4, 0, 1/4, 1) |
| 四分 | 前四分之三 | [FirstThreeFourths.svg](layout/FirstThreeFourths.svg) | (0, 0, 3/4, 1) |
| 四分 | 后四分之三 | [LastThreeFourths.svg](layout/LastThreeFourths.svg) | (1/4, 0, 3/4, 1) |
| 六分 | 上排左 | [TopLeftSixth.svg](layout/TopLeftSixth.svg) | (0, 0, 1/3, 1/2) |
| 六分 | 上排中 | [TopCenterSixth.svg](layout/TopCenterSixth.svg) | (1/3, 0, 1/3, 1/2) |
| 六分 | 上排右 | [TopRightSixth.svg](layout/TopRightSixth.svg) | (2/3, 0, 1/3, 1/2) |
| 六分 | 下排左 | [BottomLeftSixth.svg](layout/BottomLeftSixth.svg) | (0, 1/2, 1/3, 1/2) |
| 六分 | 下排中 | [BottomCenterSixth.svg](layout/BottomCenterSixth.svg) | (1/3, 1/2, 1/3, 1/2) |
| 六分 | 下排右 | [BottomRightSixth.svg](layout/BottomRightSixth.svg) | (2/3, 1/2, 1/3, 1/2) |
| 最大化 | 最大化 | [Maximize.svg](layout/Maximize.svg) | (0, 0, 1, 1) |
| 最大化 | 接近最大化 | [AlmostMaximize.svg](layout/AlmostMaximize.svg) | (1/20, 1/20, 9/10, 9/10) |
| 最大化 | 只拉满高度 | [MaximizeHeight.svg](layout/MaximizeHeight.svg) | 保留原 x 和宽度，y=0，高度占 1。图中举例 x=1/6、宽=3/8；双向箭头标出拉满的轴 |
| 居中与恢复 | 居中 | [Center.svg](layout/Center.svg) | 同尺寸窗口移到工作区中央，虚线为起点、中心刻度为目标 |
| 居中与恢复 | 恢复 | [Restore.svg](layout/Restore.svg) | 弯箭头返回已记住的窗口几何，虚线和实心框区分前后状态 |
| 缩放 | 放大 | [Larger.svg](layout/Larger.svg) | 从中心向外放大。对角箭头向外，外框表示结果 |
| 缩放 | 缩小 | [Smaller.svg](layout/Smaller.svg) | 从中心向内缩小。对角箭头向内，内框表示结果 |
| 贴边 | 贴左 | [MoveLeft.svg](layout/MoveLeft.svg) | 水平移到左边缘，窗口宽高维持原值 |
| 贴边 | 贴右 | [MoveRight.svg](layout/MoveRight.svg) | 水平移到右边缘，窗口宽高维持原值 |
| 贴边 | 贴上 | [MoveUp.svg](layout/MoveUp.svg) | 垂直移到上边缘，窗口宽高维持原值 |
| 贴边 | 贴下 | [MoveDown.svg](layout/MoveDown.svg) | 垂直移到下边缘，窗口宽高维持原值 |
| 显示器 | 移到下一块显示器 | [NextDisplay.svg](layout/NextDisplay.svg) | 屏幕序列的下一块，右侧屏内出现窗口 |
| 显示器 | 移到上一块显示器 | [PreviousDisplay.svg](layout/PreviousDisplay.svg) | 屏幕序列的上一块，左侧屏内出现窗口 |

固定区域采用填充，屏框线宽 1.2、透明度 68%，网格提示线宽 0.65、透明度 27%，目标填充 91%。箭头主要用 1.25–1.5 的圆端线。只拉满高度示例沿用源窗口横坐标和宽度。居中、贴边和切换显示器各有独立图形。放大与缩小箭头表示方向，实际步长为 30 逻辑单位。见 `crates/core/src/layout.rs:219`、`crates/core/src/layout.rs:237`、`crates/core/src/layout.rs:395`、`crates/core/src/layout.rs:435`。

## 切换器出现位置

每张 156×48。三块屏幕里是纯色桌面（与样式卡背景同色）。左边主屏带星标和菜单栏，中间有一扇焦点窗口（与样式卡背景里的窗口同色），右边留有鼠标指针。三个标记在三张图中位置一致。目标屏增加强调色轮廓，小切换器始终位于该屏中央。见 `crates/settings/ui/switcher.slint:208`、`crates/core/src/switcher/mod.rs:90`。

| OverlayPosition 枚举 | 选项 | 浅色文件 | 深色文件 |
|---|---|---|---|
| `MouseScreen` | 鼠标所在屏幕 | [MouseScreen-light.svg](position/MouseScreen-light.svg) | [MouseScreen-dark.svg](position/MouseScreen-dark.svg) |
| `FocusedWindowScreen` | 焦点窗口所在屏幕 | [FocusedWindowScreen-light.svg](position/FocusedWindowScreen-light.svg) | [FocusedWindowScreen-dark.svg](position/FocusedWindowScreen-dark.svg) |
| `PrimaryScreen` | 主屏幕 | [PrimaryScreen-light.svg](position/PrimaryScreen-light.svg) | [PrimaryScreen-dark.svg](position/PrimaryScreen-dark.svg) |

## 自定义尺寸预览

| 部件 | 尺寸与用途 | 浅色文件 | 深色文件 |
|---|---|---|---|
| 桌面 | 240×150 源图，一块纯色桌面（与样式卡背景同色）。显示宽 240，高随屏幕比例变化，居中 cover 裁切 | [Desktop-light.svg](custom/Desktop-light.svg) | [Desktop-dark.svg](custom/Desktop-dark.svg) |
| 示意窗口 | 64×44 源图。按实际矩形作九宫格拉伸，最小示例 24×16 | [Window-light.svg](custom/Window-light.svg) | [Window-dark.svg](custom/Window-dark.svg) |

**九宫格边距为上 12、右 5、下 3、左 14。** 以源图左上为原点，纵向切线 x=14、59，横向切线 y=12、41。在 24×16 目标内，左右固定区共 19，上下固定区共 15，中间仍有 5×1。标题栏圆点、页首小标记和四角落在固定区，文本摘要用长短条，伸缩区承载纸面、直边和可延长的横线。建议调用如下。

```slint
Image {
    source: @image-url("custom/Window-light.svg", nine-slice(12 5 3 14));
    image-fit: fill;
}
```

深色改选同名 `-dark.svg`。资源路径相对引用它的 Slint 文件。桌面和窗口用不同的 Image，桌面 `image-fit: cover`，窗口按 `preview-x/y/w/h` 计算位置和宽高。已有“保持当前”文字与“未取到显示器尺寸”的提示仍由 Slint 绘制；若计算结果小于 24×16，可在实际矩形内画简化轮廓以免固定区相交。预览拼图中的宽窗 144×74、窄高窗 68×110 和小窗 24×16 均采用同一素材及上述切线。依据 `crates/settings/ui/custom.slint:228`、`crates/settings/src/model.rs:443` 和 Slint 1.19 `parser/expressions.rs:718`。

## 配色与形状

- 桌面、示意窗口的颜色见“样式卡”一节，三处示例图共用；全部为纯色填充，不使用渐变。
- “出现位置”里小切换器的面板与显示器外框：浅色 `#F7FBF7`，深色 `#25353C`；目标屏的强调色轮廓浅色 `#2066BF`、深色 `#83B9FF`；小切换器里的三个色块只表示“有三个图标”。
- 样式卡小样机的面板、选中环与文字颜色写在 `crates/settings/ui/style_preview.slint`，取真实弹窗的配色。
- 素材里不再含转成路径的文字：样式卡的文字由 Slint 用系统字体绘制，其余图没有文字。
