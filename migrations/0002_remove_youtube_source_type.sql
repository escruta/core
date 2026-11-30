UPDATE sources
SET type = 'WEBSITE'
WHERE type = 'YOUTUBE_VIDEO';

ALTER TABLE sources
    DROP CONSTRAINT sources_type_check;

ALTER TABLE sources
    ADD CONSTRAINT sources_type_check CHECK (type IN ('WEBSITE', 'FILE', 'TEXT'));
