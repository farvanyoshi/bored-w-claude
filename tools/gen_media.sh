#!/usr/bin/env bash
# Rebuild the generated part of tests/fixtures/media: short clips of a
# made-up sound and picture in every format cs-media reads, and next to
# each lossy sound (NAME.EXT) what ffmpeg decodes it to (NAME.EXT.ref.flac).
# Needs ffmpeg with libopus, libvorbis, libmp3lame, libvpx and libaom, and aomenc.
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

ff "${picture[@]}" "${second[@]}" "${exact[@]}" -c:v libaom-av1 -crf 45 -b:v 0 -cpu-used 4 -g 5 -c:a libopus -b:a 32k clip-av1.webm
ff -i clip-av1.webm "${exact[@]}" -c copy -movflags +faststart clip-av1.mp4
ff -i clip-av1.webm "${exact[@]}" -c copy -movflags frag_keyframe+empty_moov+default_base_moof clip-av1-frag.mp4

# AV1 with everything its encoder has, for the decoder alone
raw=$(mktemp -d)
trap 'rm -r "$raw"' EXIT
source() { # NAME FORMAT FILTER
    ff -f lavfi -i "$3" -pix_fmt "$2" -strict -1 "$raw/$1.y4m"
}
moving="testsrc2=s=208x120:r=25:d=1,rotate=a=n*0.03:c=gray,zoompan=z='1+0.01*on':d=1:s=208x120:fps=25,noise=alls=8:allf=t"
source 420 yuv420p "$moving"
source 420-10 yuv420p10le "$moving"
source 422-10 yuv422p10le "$moving"
source 444 yuv444p "testsrc=s=160x96:r=25:d=1,drawgrid=w=20:h=12:color=white"
av1() { # NAME SOURCE OPTIONS...
    aomenc -q --ivf --end-usage=q -o "$1.ivf" "$raw/$2.y4m" "${@:3}" >/dev/null
}
av1 av1-tools 420 --limit=24 --cpu-used=1 --cq-level=50 --sb-size=128
av1 av1-superres 420-10 --limit=12 --cpu-used=2 --cq-level=45 --film-grain-test=14 --superres-mode=1 --superres-denominator=13 --superres-kf-denominator=11
av1 av1-scaled 420 --limit=16 --cpu-used=2 --cq-level=50 --resize-mode=1 --resize-denominator=13 --resize-kf-denominator=9
av1 av1-tiles 422-10 --limit=10 --profile=2 --cpu-used=2 --cq-level=45 --sb-size=64 --tile-columns=1 --tile-rows=1 --num-tile-groups=2 --enable-qm=1 --deltaq-mode=2 --delta-lf-mode=1 --aq-mode=2
av1 av1-screen 444 --limit=8 --profile=1 --cpu-used=2 --cq-level=30 --tune-content=screen --enable-intrabc=1 --kf-max-dist=4
av1 av1-exact 420 --limit=1 --cpu-used=2 --lossless=1 --monochrome
