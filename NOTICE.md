# 版权、来源与第三方许可

## TextGO

上游项目为 [C5H12O5/TextGO](https://github.com/C5H12O5/TextGO)。上游 Cargo 元数据列出的作者为 Xylitol，许可证为 `GPL-3.0-or-later`。TextGO 原有部分的版权归原权利人所有。移植和修改后的文件保留适用的上游版权与许可声明，相关源码文件头记录了来源和修改情况。

RustyText 使用 `GPL-3.0-or-later`。GPL 第 3 版正文见 [LICENSE](LICENSE)。

## 界面图标

`app/rustytext-native/assets/icons/` 中来自工作区 IconPark 图标库的 SVG 按 [IconPark](https://github.com/bytedance/IconPark) 的 Apache License 2.0 条款使用，完整许可见 [licenses/Apache-2.0.txt](licenses/Apache-2.0.txt)。RustyText 在界面中按主题着色，部分图标经过尺寸或路径调整。该目录中各图标原有的版权与许可声明继续适用。

RustyText 的应用图标 `app/rustytext-native/assets/app.ico` 使用 Canva 可画制作。如设计中使用了平台素材或模板，公开分发时须遵循相应的授权条款。

## 可选 RapidOCR 引擎

设置页可按需下载的 RapidOCR 引擎使用 [RapidAI/RapidOCR](https://github.com/RapidAI/RapidOCR) 转换的 PP-OCRv4 ONNX 模型（`ch_PP-OCRv4_det_mobile.onnx`、`ch_PP-OCRv4_rec_mobile.onnx`）与 PaddleOCR 识别字典 `ppocr_keys_v1.txt`。模型源自 [PaddlePaddle/PaddleOCR](https://github.com/PaddlePaddle/PaddleOCR) 官方权重，按 Apache License 2.0 分发；完整许可见 [licenses/Apache-2.0.txt](licenses/Apache-2.0.txt)。运行时依赖 ONNX Runtime（MIT License），静态链接进扩展组件。上述模型权重未作修改，仅原样打包。

## 依赖与安装包分发

Rust 依赖各自的许可证以对应版本的发布包为准，锁定版本见 [Cargo.lock](Cargo.lock)。公开分发安装包时，应随产物提供适用的许可与声明，并在同一发布页提供与安装包对应的源码版本。对应源码应包含用于构建和安装该版本的脚本与配置。发布清单应以该版本实际分发的组件为准。
