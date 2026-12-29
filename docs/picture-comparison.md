# See the compression

The same picture from this project and from OBS Studio 33.0.3, both on one RTX 4070 Ti: 1080p59.94, AV1, at 2 and 1 Mbps. These bitrates are far below what 1080p60 needs. They are here because they make the damage easy to see.

**At 2 Mbps the two are close. At 1 Mbps both break into blocks.**

Click a picture to open it at full size, 1920×1080. The enlarged areas show each pixel as a 2×2 square, with no smoothing. No file here adds compression of its own: all are lossless WebP.

## Animation, moving camera and fur

VMAF of this 2 s scene, this project / OBS: **72.9 / 78.0** at 2 Mbps and **55.4 / 63.0** at 1 Mbps. OBS is ahead here.

| Original | This project | OBS |
|---|---|---|
| <a href="images/comparison/bunny-original.webp"><img src="images/comparison/bunny-original.webp" alt="Big Buck Bunny. Original"></a> | <a href="images/comparison/bunny-2mbps-project.webp"><img src="images/comparison/bunny-2mbps-project.webp" alt="Big Buck Bunny. This project, 2 Mbps"></a> | <a href="images/comparison/bunny-2mbps-obs.webp"><img src="images/comparison/bunny-2mbps-obs.webp" alt="Big Buck Bunny. OBS, 2 Mbps"></a> |
| | **AV1, 2 Mbps** | **AV1, 2 Mbps** |
| <a href="images/comparison/bunny-original.webp"><img src="images/comparison/bunny-original.webp" alt="Big Buck Bunny. Original"></a> | <a href="images/comparison/bunny-1mbps-project.webp"><img src="images/comparison/bunny-1mbps-project.webp" alt="Big Buck Bunny. This project, 1 Mbps"></a> | <a href="images/comparison/bunny-1mbps-obs.webp"><img src="images/comparison/bunny-1mbps-obs.webp" alt="Big Buck Bunny. OBS, 1 Mbps"></a> |
| | **AV1, 1 Mbps** | **AV1, 1 Mbps** |

### Enlarged

<img src="images/comparison/bunny-zoom-face.webp" width="100%" alt="Fur and an eye: original, this project, and OBS, in AV1 at 2 and 1 Mbps">

<img src="images/comparison/bunny-zoom-fox.webp" width="100%" alt="A face against leaves: original, this project, and OBS, in AV1 at 2 and 1 Mbps">

## Camera footage, people and a flag

VMAF of this 2 s scene, this project / OBS: **71.0 / 72.0** at 2 Mbps and **32.3 / 30.1** at 1 Mbps.

| Original | This project | OBS |
|---|---|---|
| <a href="images/comparison/fans-original.webp"><img src="images/comparison/fans-original.webp" alt="Football fans with a flag. Original"></a> | <a href="images/comparison/fans-2mbps-project.webp"><img src="images/comparison/fans-2mbps-project.webp" alt="Football fans with a flag. This project, 2 Mbps"></a> | <a href="images/comparison/fans-2mbps-obs.webp"><img src="images/comparison/fans-2mbps-obs.webp" alt="Football fans with a flag. OBS, 2 Mbps"></a> |
| | **AV1, 2 Mbps** | **AV1, 2 Mbps** |
| <a href="images/comparison/fans-original.webp"><img src="images/comparison/fans-original.webp" alt="Football fans with a flag. Original"></a> | <a href="images/comparison/fans-1mbps-project.webp"><img src="images/comparison/fans-1mbps-project.webp" alt="Football fans with a flag. This project, 1 Mbps"></a> | <a href="images/comparison/fans-1mbps-obs.webp"><img src="images/comparison/fans-1mbps-obs.webp" alt="Football fans with a flag. OBS, 1 Mbps"></a> |
| | **AV1, 1 Mbps** | **AV1, 1 Mbps** |

### Enlarged

<img src="images/comparison/fans-zoom-shirt.webp" width="100%" alt="A drawing on a shirt: original, this project, and OBS, in AV1 at 2 and 1 Mbps">

<img src="images/comparison/fans-zoom-flag.webp" width="100%" alt="Folds of a moving flag: original, this project, and OBS, in AV1 at 2 and 1 Mbps">

## How to read this

- **One picture is not the whole video.** An encoder spends its bits unevenly, so the next picture can favor the other side. The [scores](measurements.md#low-bitrates) cover all 960 pictures of the test.
- Each picture carries a number, in the black and white squares at the top left. It proves that the three are the same moment.
- Both programs were asked for the same bitrate. Over the whole test this project spent 1.84 and 0.93 Mbps, and OBS 1.86 and 0.92.
- Recorded on 28 December 2026. [Method](measurements.md#picture-quality-next-to-obs)

## Credits

These pictures are not under the license of this repository.

- **Big Buck Bunny**: © 2008 Blender Foundation, [bigbuckbunny.org](https://peach.blender.org), [CC BY 3.0](https://creativecommons.org/licenses/by/3.0/).
- **World Cup**: © James Leslie Skinner, from the [AOM test set](https://media.xiph.org/video/aomctc/test_set/a2_2k/), [CC BY-SA 4.0](https://creativecommons.org/licenses/by-sa/4.0/). The pictures made from it keep that license.

Changes to both: numbered, compressed, cropped, and enlarged, as described above.
