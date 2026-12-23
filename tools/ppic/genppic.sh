#!bash
mkdir tmp
mogrify -format png -path tmp -resize 256x256^ -gravity Center -extent 256x256 src/*
cp -n tmp/* ../../app/src/main/assets/view/ppic/pic/
rm -rf tmp
