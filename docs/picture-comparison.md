# See the compression

The same moment from the original, from this project, and from OBS Studio 33.0.3, all on one RTX 4070 Ti, in AV1. In the enlarged areas every pixel is a square, with no smoothing. No file here adds compression of its own: all are lossless WebP.

## 720p at 3 Mbps

A 1080p input shrunk to 720p. Version 0.3.1 changed the filter that does it, so 0.3.0 and 0.3.1 stand side by side. Look at the crest, the letters, and the edges of the eyes.

<img src="images/comparison/fans-720-face.webp" width="100%" alt="A face, a shirt with a crest, and letters, enlarged: original, 0.3.0, 0.3.1, and OBS, in AV1 at 3 Mbps">

<img src="images/comparison/bunny-720-face.webp" width="100%" alt="Fur and an eye, enlarged: original, 0.3.0, 0.3.1, and OBS, in AV1 at 3 Mbps">

<img src="images/comparison/bunny-720-fox.webp" width="100%" alt="A cartoon face against grass, enlarged: original, 0.3.0, 0.3.1, and OBS, in AV1 at 3 Mbps">

| VMAF of the 2 s scene, mean of three recordings | 0.3.0 | 0.3.1 | OBS |
|---|---|---|---|
| Football fans | 75.0 | 77.9 | 79.3 |
| Animation | 76.4 | 79.3 | 82.0 |

OBS stays ahead in both scenes. Over the eight scenes of the test the distance is 0.7 points.

### Full size

| Original, 1080p | This project 0.3.1, 720p | OBS, 720p |
|---|---|---|
| <a href="images/comparison/fans-original.webp"><img src="images/comparison/fans-original.webp" alt="Football fans with a flag. Original"></a> | <a href="images/comparison/fans-720-project.webp"><img src="images/comparison/fans-720-project.webp" alt="Football fans with a flag. This project, 720p at 3 Mbps"></a> | <a href="images/comparison/fans-720-obs.webp"><img src="images/comparison/fans-720-obs.webp" alt="Football fans with a flag. OBS, 720p at 3 Mbps"></a> |

## 1080p at 6 Mbps

Nothing is scaled here, and the two are level: 87.4 for this project and 87.2 for OBS in this scene. Recorded with 0.3.0.

<img src="images/comparison/fans-1080-face.webp" width="100%" alt="The same face and shirt, enlarged: original, this project, and OBS, in AV1 at 6 Mbps">

## How to read this

- **One picture is not the whole video.** An encoder spends its bits unevenly, so the next picture can favor the other side. The [scores](measurements.md#a-sharper-720p-in-031) cover all 960 pictures of the test.
- Each picture carries a number, in the black and white squares at the top left. It proves that they are the same moment.
- Both programs were asked for the same bitrate. At 720p, 0.3.1 spent 2.93 Mbps in this recording and OBS 2.85.
- Recorded on 31 December 2026. [Method](measurements.md#picture-quality-next-to-obs)

## Credits

These pictures are not under the license of this repository.

- **Big Buck Bunny**: © 2008 Blender Foundation, [bigbuckbunny.org](https://peach.blender.org), [CC BY 3.0](https://creativecommons.org/licenses/by/3.0/).
- **World Cup**: © James Leslie Skinner, from the [AOM test set](https://media.xiph.org/video/aomctc/test_set/a2_2k/), [CC BY-SA 4.0](https://creativecommons.org/licenses/by-sa/4.0/). The pictures made from it keep that license.

Changes to both: numbered, compressed, cropped, and enlarged, as described above.
