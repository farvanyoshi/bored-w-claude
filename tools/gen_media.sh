#!/usr/bin/env bash
# Rebuild the generated part of tests/fixtures/media: short clips of a
# made-up sound and picture in every format cs-media reads, and next to
# each lossy sound (NAME.EXT) what ffmpeg decodes it to (NAME.EXT.ref.flac).
# Needs ffmpeg with libopus, libvorbis, libmp3lame and libvpx.
# The vp8-*/vp9-* files are test vectors of libvpx and are not made here.
set -euo pipefail
cd "$(dirname "$0")/../tests/fixtures/media"
ff() { ffmpeg -nostdin -v error -y -bitexact "$@"; }
exact=(-map_metadata -1 -flags +bitexact -fflags +bitexact)

# a sweep left, a chord with clicks right, and silence at the end
sound() { echo "aevalsrc=exprs='st(0,lt(t,0.4));${1}':s=$2:d=$3"; }
L='ld(0)*0.4*sin(2*PI*(200*t+9000*t*t))'
R='ld(0)*(0.2*sin(2*PI*440*t)+0.15*sin(2*PI*554*t)+0.3*lt(mod(t,0.13),0.0004))'
stereo=(-f lavfi -i "$(sound "$L|st(0,lt(t,0.4));$R" 48000 0.5)")
cd44=(-f lavfi -i "$(sound "$L|st(0,lt(t,0.4));$R" 44100 0.5)")
six=(-f lavfi -i "$(sound "$L|$R|0.2*sin(2*PI*300*t)|0.3*sin(2*PI*60*t)|0.1*sin(2*PI*700*t)|0.1*sin(2*PI*900*t)" 48000 0.3):c=5.1")
# a buzz with formants that move, which Opus takes for speech
voice="0.3*sin(2*PI*140*t)*(1+0.8*sin(2*PI*3*t))+0.15*sin(2*PI*700*t+2*sin(2*PI*4*t))*abs(sin(2*PI*70*t))+0.1*sin(2*PI*1800*t)*abs(sin(2*PI*70*t))"
speech=(-f lavfi -i "aevalsrc=exprs='$voice':s=48000:d=0.5")
picture=(-f lavfi -i "testsrc2=s=96x64:r=10:d=1,format=yuv420p")
second=(-f lavfi -i "aevalsrc=exprs='0.3*sin(2*PI*440*t)|0.3*sin(2*PI*660*t)':s=48000:d=1")

ff "${stereo[@]}" "${exact[@]}" -c:a pcm_s16le s16.wav
ff -i s16.wav "${exact[@]}" -c:a flac s16.flac
ff -i s16.wav "${exact[@]}" -c:a flac s16.ogg
ff "${speech[@]}" "${exact[@]}" -ar 8000 -c:a pcm_s24le s24.wav
ff -i s24.wav "${exact[@]}" -c:a flac s24.flac
ff "${speech[@]}" "${exact[@]}" -ar 8000 -c:a pcm_mulaw mulaw.wav
ff "${speech[@]}" "${exact[@]}" -ar 8000 -c:a pcm_f32le f32.wav

ff "${cd44[@]}" "${exact[@]}" -c:a libmp3lame -b:a 128k -joint_stereo 1 stereo.mp3
ff "${speech[@]}" "${exact[@]}" -ar 22050 -c:a libmp3lame -q:a 5 mono22.mp3
ff "${cd44[@]}" "${exact[@]}" -c:a libvorbis -q:a 3 stereo.ogg
ff "${six[@]}" "${exact[@]}" -c:a libvorbis -q:a 2 six.ogg
ff "${stereo[@]}" "${exact[@]}" -c:a libopus -b:a 96k celt.opus
ff "${speech[@]}" "${exact[@]}" -c:a libopus -application voip -b:a 12k silk.opus
ff "${speech[@]}" "${exact[@]}" -c:a libopus -application voip -b:a 28k hybrid.opus
for f in stereo.mp3 mono22.mp3 stereo.ogg six.ogg celt.opus silk.opus hybrid.opus; do
    decoder=()
    [[ $f == *.opus ]] && decoder=(-c:a libopus) # exact, unlike ffmpeg's own
    ff "${decoder[@]}" -i "$f" "${exact[@]}" -c:a flac -sample_fmt s16 "$f.ref.flac"
done
# the same packets in other containers
ff -i celt.opus "${exact[@]}" -c copy celt.webm
ff -i celt.opus "${exact[@]}" -c copy celt.mp4
ff -i stereo.ogg "${exact[@]}" -c copy stereo.webm
ff -i stereo.mp3 "${exact[@]}" -c copy stereo.mp4
ff -i s16.flac "${exact[@]}" -c copy s16.mp4

ff "${picture[@]}" "${second[@]}" "${exact[@]}" -c:v libvpx -b:v 60k -g 5 -c:a libvorbis -q:a 0 clip-vp8.webm
ff "${picture[@]}" "${second[@]}" "${exact[@]}" -c:v libvpx-vp9 -b:v 60k -g 5 -c:a libopus -b:a 32k clip-vp9.webm
ff -i clip-vp9.webm "${exact[@]}" -c copy -movflags +faststart clip-vp9.mp4
ff -i clip-vp9.webm "${exact[@]}" -c copy -movflags frag_keyframe+empty_moov+default_base_moof clip-vp9-frag.mp4
